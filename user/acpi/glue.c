// The ACPI server's use of uACPI: bring up the namespace, drive the
// embedded controller, and answer questions about power (S5, the power
// button, the lid, AC and batteries). The Rust side (user/src/bin/acpi.rs)
// provides uACPI's kernel API, the port accesses and the main loop, and
// turns what this file reports into text.

#include <uacpi/acpi.h>
#include <uacpi/internal/opregion.h>
#include <uacpi/kernel_api.h>
#include <uacpi/event.h>
#include <uacpi/namespace.h>
#include <uacpi/notify.h>
#include <uacpi/opregion.h>
#include <uacpi/resources.h>
#include <uacpi/sleep.h>
#include <uacpi/tables.h>
#include <uacpi/uacpi.h>
#include <uacpi/utilities.h>

// From the Rust side.
extern uint64_t kiln_port_read(uint16_t port, uint8_t size);
extern void kiln_port_write(uint16_t port, uint8_t size, uint64_t value);
extern void kiln_event(uint32_t kind, uint64_t value);
extern void kiln_defer(void (*fn)(void *), void *ctx);
extern uint64_t kiln_now_ns(void);

enum {
    EV_POWER_BUTTON = 1,
    EV_LID = 2,
    EV_AC = 3,
    EV_BATTERY = 4,
    EV_EC_QUERY = 5,
    EV_SLEEP_BUTTON = 6,
};

#define MAX_BATTERIES 4

static struct {
    uint32_t notifications; // every Notify(), handled or not
    uint32_t ecam_reads, ecam_writes, ecam_refused; // SystemMemory regions on PCI config space
    uacpi_namespace_node *lid, *ac, *pwrbtn;
    uacpi_namespace_node *bat[MAX_BATTERIES];
    uint32_t nbat;
    uint32_t fixed_power_button;
} dev;

// ---------------------------------------------------------------------------
// The embedded controller (ACPI 12): ports for commands and data, a GPE for
// its events, and the EmbeddedControl address space the AML reads and
// writes through it.

#define EC_OBF 0x01     // output buffer full: data for us
#define EC_IBF 0x02     // input buffer full: it hasn't taken the last byte
#define EC_SCI_EVT 0x20 // it has an event (query) pending
#define EC_READ 0x80
#define EC_WRITE 0x81
#define EC_QUERY 0x84

static struct {
    uint32_t present;
    uint16_t data, cmd;
    uacpi_namespace_node *node;
    uint32_t gpe; // UINT32_MAX: none
    uint32_t queries, errors;
} ec = { .gpe = UINT32_MAX };

static uint8_t ec_status(void) {
    return (uint8_t)kiln_port_read(ec.cmd, 1);
}

static int ec_wait(uint8_t mask, uint8_t want) {
    uint64_t end = kiln_now_ns() + 100 * 1000000ull;
    while ((ec_status() & mask) != want) {
        if (kiln_now_ns() > end) {
            ec.errors++;
            return 0;
        }
    }
    return 1;
}

static int ec_send(uint16_t port, uint8_t v) {
    if (!ec_wait(EC_IBF, 0))
        return 0;
    kiln_port_write(port, 1, v);
    return 1;
}

static int ec_recv(uint8_t *out) {
    if (!ec_wait(EC_OBF, EC_OBF))
        return 0;
    *out = (uint8_t)kiln_port_read(ec.data, 1);
    return 1;
}

static int ec_read(uint8_t addr, uint8_t *out) {
    return ec_send(ec.cmd, EC_READ) && ec_send(ec.data, addr) && ec_recv(out);
}

static int ec_write(uint8_t addr, uint8_t v) {
    return ec_send(ec.cmd, EC_WRITE) && ec_send(ec.data, addr) && ec_send(ec.data, v) && ec_wait(EC_IBF, 0);
}

static uacpi_status ec_region(uacpi_region_op op, uacpi_handle data) {
    if (op == UACPI_REGION_OP_ATTACH || op == UACPI_REGION_OP_DETACH)
        return UACPI_STATUS_OK;
    if (op != UACPI_REGION_OP_READ && op != UACPI_REGION_OP_WRITE)
        return UACPI_STATUS_INVALID_ARGUMENT;
    uacpi_region_rw_data *rw = data;
    if (op == UACPI_REGION_OP_READ)
        rw->value = 0;
    // Wider fields are consecutive bytes, least significant first.
    for (uint8_t i = 0; i < rw->byte_width; i++) {
        uint8_t addr = (uint8_t)(rw->offset + i);
        if (op == UACPI_REGION_OP_READ) {
            uint8_t b;
            if (!ec_read(addr, &b))
                return UACPI_STATUS_HARDWARE_TIMEOUT;
            rw->value |= (uint64_t)b << (8 * i);
        } else if (!ec_write(addr, (uint8_t)(rw->value >> (8 * i)))) {
            return UACPI_STATUS_HARDWARE_TIMEOUT;
        }
    }
    return UACPI_STATUS_OK;
}

static const char hex[] = "0123456789ABCDEF";

// Run the _Qxx method for each event the EC has queued, then let its GPE
// fire again. Deferred work: AML may run here, and it may use the EC.
static void ec_queries(void *ctx) {
    (void)ctx;
    for (int n = 0; n < 16 && (ec_status() & EC_SCI_EVT); n++) {
        uint8_t q;
        if (!ec_send(ec.cmd, EC_QUERY) || !ec_recv(&q) || q == 0)
            break;
        char method[5] = { '_', 'Q', hex[q >> 4], hex[q & 15], 0 };
        ec.queries++;
        uacpi_execute_simple(ec.node, method);
        kiln_event(EV_EC_QUERY, q);
    }
    uacpi_finish_handling_gpe(UACPI_NULL, (uacpi_u16)ec.gpe);
}

static uacpi_interrupt_ret ec_gpe(uacpi_handle ctx, uacpi_namespace_node *gpe_dev, uacpi_u16 idx) {
    (void)ctx, (void)gpe_dev, (void)idx;
    kiln_defer(ec_queries, UACPI_NULL);
    return UACPI_INTERRUPT_HANDLED; // re-enabled by uacpi_finish_handling_gpe
}

static uacpi_iteration_decision ec_ports(void *user, uacpi_resource *r) {
    uint32_t *n = user;
    uint16_t port;
    if (r->type == UACPI_RESOURCE_TYPE_IO)
        port = r->io.minimum;
    else if (r->type == UACPI_RESOURCE_TYPE_FIXED_IO)
        port = r->fixed_io.address;
    else
        return UACPI_ITERATION_DECISION_CONTINUE;
    // The first I/O resource is the data port, the second the command port.
    if ((*n)++ == 0)
        ec.data = port;
    else
        ec.cmd = port;
    return *n == 2 ? UACPI_ITERATION_DECISION_BREAK : UACPI_ITERATION_DECISION_CONTINUE;
}

static uacpi_iteration_decision first_device(void *user, uacpi_namespace_node *node, uacpi_u32 depth) {
    (void)depth;
    *(uacpi_namespace_node **)user = node;
    return UACPI_ITERATION_DECISION_BREAK;
}

// Find the EC: the ECDT names it (and its ports) for use before its
// device's _CRS can run; otherwise the first PNP0C09 device.
static void ec_find(void) {
    uacpi_table t;
    if (uacpi_table_find_by_signature("ECDT", &t) == UACPI_STATUS_OK) {
        struct acpi_ecdt *e = t.ptr;
        if (e->ec_control.address_space_id == UACPI_ADDRESS_SPACE_SYSTEM_IO && e->ec_control.address) {
            ec.cmd = (uint16_t)e->ec_control.address;
            ec.data = (uint16_t)e->ec_data.address;
            ec.gpe = e->gpe_bit;
            uacpi_namespace_node_find(UACPI_NULL, e->ec_id, &ec.node);
        }
        uacpi_table_unref(&t);
    }
    if (!ec.node)
        uacpi_find_devices("PNP0C09", first_device, &ec.node);
    if (!ec.node)
        return;
    if (!ec.cmd) {
        uint32_t n = 0;
        uacpi_for_each_device_resource(ec.node, "_CRS", ec_ports, &n);
        if (n < 2)
            return;
    }
    uint64_t gpe;
    if (uacpi_eval_simple_integer(ec.node, "_GPE", &gpe) == UACPI_STATUS_OK)
        ec.gpe = (uint32_t)gpe;
    ec.present = 1;
}

// ---------------------------------------------------------------------------
// Events

static uacpi_interrupt_ret power_button(uacpi_handle ctx) {
    (void)ctx;
    kiln_event(EV_POWER_BUTTON, 0);
    return UACPI_INTERRUPT_HANDLED;
}

static uacpi_status notified(uacpi_handle ctx, uacpi_namespace_node *node, uacpi_u64 value) {
    uint32_t kind = (uint32_t)(uintptr_t)ctx;
    if (kind == EV_LID) {
        uint64_t open = 1;
        uacpi_eval_simple_integer(node, "_LID", &open);
        kiln_event(EV_LID, open);
    } else if (kind == EV_AC) {
        uint64_t online = 0;
        uacpi_eval_simple_integer(node, "_PSR", &online);
        kiln_event(EV_AC, online);
    } else if (kind == EV_POWER_BUTTON) {
        if (value == 0x80)
            kiln_event(EV_POWER_BUTTON, 0);
    } else {
        kiln_event(kind, value);
    }
    return UACPI_STATUS_OK;
}

// On the root node: sees every Notify() the firmware sends (processors,
// thermal zones, hot-plug...), so none is reported as having no listener.
static uacpi_status counted(uacpi_handle ctx, uacpi_namespace_node *node, uacpi_u64 value) {
    (void)ctx, (void)node, (void)value;
    dev.notifications++;
    return UACPI_STATUS_OK;
}

struct collect {
    uint32_t kind;
};

static uacpi_iteration_decision found(void *user, uacpi_namespace_node *node, uacpi_u32 depth) {
    (void)depth;
    uint32_t kind = ((struct collect *)user)->kind;
    if (kind == EV_LID && !dev.lid)
        dev.lid = node;
    else if (kind == EV_AC && !dev.ac)
        dev.ac = node;
    else if (kind == EV_POWER_BUTTON && !dev.pwrbtn)
        dev.pwrbtn = node;
    else if (kind == EV_BATTERY && dev.nbat < MAX_BATTERIES)
        dev.bat[dev.nbat++] = node;
    else
        return UACPI_ITERATION_DECISION_CONTINUE;
    uacpi_install_notify_handler(node, notified, (uacpi_handle)(uintptr_t)kind);
    return UACPI_ITERATION_DECISION_CONTINUE;
}

static void find_devices(const char *hid, uint32_t kind) {
    struct collect c = { kind };
    uacpi_find_devices(hid, found, &c);
}

// ---------------------------------------------------------------------------
// Start-up

// ---------------------------------------------------------------------------
// SystemMemory, with PCI configuration space (ECAM) redirected
//
// Firmware often reads a device's configuration registers through a
// SystemMemory region over the MCFG's window (on the development laptop,
// \_SB.PCI0.CNVW, the Wi-Fi's). The kernel won't map that window (it would
// let this server move any device's BARs or MSI), so accesses inside it go
// through pci_addr_config, where the kernel's checks apply. Everything else
// is mapped, as uACPI's own handler does.

#define MAX_ECAM 4
static struct ecam {
    uint64_t base;
    uint8_t bus_start, bus_end;
} ecams[MAX_ECAM];
static int necam;

static void ecam_find(void) {
    uacpi_table t;
    if (uacpi_table_find_by_signature("MCFG", &t) != UACPI_STATUS_OK)
        return;
    struct acpi_mcfg *m = t.ptr;
    size_t n = (m->hdr.length - sizeof(*m)) / sizeof(m->entries[0]);
    for (size_t i = 0; i < n && necam < MAX_ECAM; i++) {
        if (m->entries[i].segment != 0)
            continue;
        ecams[necam++] = (struct ecam){m->entries[i].address, m->entries[i].start_bus, m->entries[i].end_bus};
    }
    uacpi_table_unref(&t);
}

static const struct ecam *ecam_of(uint64_t pa, uint64_t len) {
    for (int i = 0; i < necam; i++) {
        uint64_t lo = ecams[i].base + ((uint64_t)ecams[i].bus_start << 20);
        uint64_t hi = ecams[i].base + (((uint64_t)ecams[i].bus_end + 1) << 20);
        if (pa < hi && pa + len > lo)
            return &ecams[i];
    }
    return UACPI_NULL;
}

struct mem_ctx {
    uint64_t phys, size;
    uint8_t *virt; // UACPI_NULL: in ECAM
};

static uacpi_status ecam_rw(uacpi_region_op op, uint64_t pa, uint8_t width, uint64_t *value) {
    const struct ecam *e = ecam_of(pa, width);
    if (!e)
        return UACPI_STATUS_INVALID_ARGUMENT;
    // A function's 4 KiB: bus, device, function from the offset.
    uint32_t page = (uint32_t)((pa - e->base) >> 12);
    uacpi_pci_address a = {.segment = 0,
                           .bus = (uint8_t)(page >> 8),
                           .device = (uint8_t)((page >> 3) & 31),
                           .function = (uint8_t)(page & 7)};
    uacpi_size off = pa & 0xFFF;
    if (off + width > 0x1000)
        return UACPI_STATUS_INVALID_ARGUMENT;
    uacpi_handle h;
    uacpi_status st = uacpi_kernel_pci_device_open(a, &h);
    if (st != UACPI_STATUS_OK)
        return st;
    if (width == 8) { // two dwords
        uint64_t lo = *value & 0xFFFFFFFF, hi = *value >> 32;
        st = ecam_rw(op, pa, 4, &lo);
        if (st == UACPI_STATUS_OK)
            st = ecam_rw(op, pa + 4, 4, &hi);
        *value = lo | hi << 32;
    } else if (op == UACPI_REGION_OP_READ) {
        uacpi_u8 b;
        uacpi_u16 w;
        uacpi_u32 d;
        st = width == 1   ? uacpi_kernel_pci_read8(h, off, &b)
             : width == 2 ? uacpi_kernel_pci_read16(h, off, &w)
                          : uacpi_kernel_pci_read32(h, off, &d);
        *value = width == 1 ? b : width == 2 ? w : d;
    } else {
        st = width == 1   ? uacpi_kernel_pci_write8(h, off, (uacpi_u8)*value)
             : width == 2 ? uacpi_kernel_pci_write16(h, off, (uacpi_u16)*value)
                          : uacpi_kernel_pci_write32(h, off, (uacpi_u32)*value);
    }
    uacpi_kernel_pci_device_close(h);
    return st;
}

static uacpi_status mem_region(uacpi_region_op op, uacpi_handle data) {
    switch (op) {
    case UACPI_REGION_OP_ATTACH: {
        uacpi_region_attach_data *d = data;
        struct mem_ctx *c = uacpi_kernel_alloc(sizeof(*c));
        if (!c)
            return UACPI_STATUS_OUT_OF_MEMORY;
        c->phys = d->generic_info.base;
        c->size = d->generic_info.length;
        c->virt = UACPI_NULL;
        if (!ecam_of(c->phys, c->size)) {
            c->virt = uacpi_kernel_map(c->phys, c->size);
            if (c->virt == UACPI_MAP_FAILED) {
                uacpi_kernel_free(c, sizeof(*c));
                return UACPI_STATUS_MAPPING_FAILED;
            }
        }
        d->out_region_context = c;
        return UACPI_STATUS_OK;
    }
    case UACPI_REGION_OP_DETACH: {
        uacpi_region_detach_data *d = data;
        struct mem_ctx *c = d->region_context;
        if (c->virt)
            uacpi_kernel_unmap(c->virt, c->size);
        uacpi_kernel_free(c, sizeof(*c));
        return UACPI_STATUS_OK;
    }
    case UACPI_REGION_OP_READ:
    case UACPI_REGION_OP_WRITE: {
        uacpi_region_rw_data *d = data;
        struct mem_ctx *c = d->region_context;
        if (!c->virt) {
            uacpi_status st = ecam_rw(op, d->address, d->byte_width, &d->value);
            if (st != UACPI_STATUS_OK)
                dev.ecam_refused++;
            else if (op == UACPI_REGION_OP_READ)
                dev.ecam_reads++;
            else
                dev.ecam_writes++;
            return st;
        }
        volatile uint8_t *p = c->virt + (d->address - c->phys);
        if (op == UACPI_REGION_OP_READ) {
            switch (d->byte_width) {
            case 1: d->value = *p; break;
            case 2: d->value = *(volatile uint16_t *)p; break;
            case 4: d->value = *(volatile uint32_t *)p; break;
            case 8: d->value = *(volatile uint64_t *)p; break;
            default: return UACPI_STATUS_INVALID_ARGUMENT;
            }
        } else {
            switch (d->byte_width) {
            case 1: *p = (uint8_t)d->value; break;
            case 2: *(volatile uint16_t *)p = (uint16_t)d->value; break;
            case 4: *(volatile uint32_t *)p = (uint32_t)d->value; break;
            case 8: *(volatile uint64_t *)p = d->value; break;
            default: return UACPI_STATUS_INVALID_ARGUMENT;
            }
        }
        return UACPI_STATUS_OK;
    }
    default:
        return UACPI_STATUS_INVALID_ARGUMENT;
    }
}

// uACPI installs its own SystemMemory handler on the root; swap in ours.
static uacpi_status mem_handler_install(void) {
    uacpi_namespace_node *root = uacpi_namespace_root();
    uacpi_address_space_handlers *hs = uacpi_node_get_address_space_handlers(root);
    for (uacpi_address_space_handler *h = hs ? hs->head : UACPI_NULL; h; h = h->next) {
        if (h->space == UACPI_ADDRESS_SPACE_SYSTEM_MEMORY) {
            uacpi_status st = uacpi_uninstall_address_space_handler(root, UACPI_ADDRESS_SPACE_SYSTEM_MEMORY, h->callback);
            if (st != UACPI_STATUS_OK)
                return st;
            break;
        }
    }
    return uacpi_install_address_space_handler(root, UACPI_ADDRESS_SPACE_SYSTEM_MEMORY, mem_region, UACPI_NULL);
}

// Where start-up stopped, if it did.
static const char *stage = "";

const char *kiln_acpi_stage(void) {
    return stage;
}

uint32_t kiln_acpi_start(void) {
    uacpi_status st;
    stage = "reading the tables";
    if ((st = uacpi_initialize(0)) != UACPI_STATUS_OK)
        return st;
    stage = "installing the memory handler";
    ecam_find();
    if ((st = mem_handler_install()) != UACPI_STATUS_OK)
        return st;
    stage = "loading the AML namespace";
    if ((st = uacpi_namespace_load()) != UACPI_STATUS_OK)
        return st;
    // The EC's address space before the namespace is initialized: _STA
    // and _INI methods often read it.
    ec_find();
    if (ec.present) {
        stage = "connecting the embedded controller";
        st = uacpi_install_address_space_handler(ec.node, UACPI_ADDRESS_SPACE_EMBEDDED_CONTROLLER, ec_region,
                                                 UACPI_NULL);
        if (st != UACPI_STATUS_OK)
            ec.present = 0;
    }
    stage = "initializing the namespace (_STA, _INI)";
    if ((st = uacpi_namespace_initialize()) != UACPI_STATUS_OK)
        return st;

    stage = "setting up events";
    dev.fixed_power_button =
        uacpi_install_fixed_event_handler(UACPI_FIXED_EVENT_POWER_BUTTON, power_button, UACPI_NULL) ==
        UACPI_STATUS_OK;
    uacpi_install_notify_handler(uacpi_namespace_root(), counted, UACPI_NULL);
    find_devices("PNP0C0C", EV_POWER_BUTTON);
    find_devices("PNP0C0D", EV_LID);
    find_devices("ACPI0003", EV_AC);
    find_devices("PNP0C0A", EV_BATTERY);
    if (ec.present && ec.gpe != UINT32_MAX) {
        if (uacpi_install_gpe_handler(UACPI_NULL, (uacpi_u16)ec.gpe, UACPI_GPE_TRIGGERING_EDGE, ec_gpe,
                                      UACPI_NULL) == UACPI_STATUS_OK)
            uacpi_enable_gpe(UACPI_NULL, (uacpi_u16)ec.gpe);
        else
            ec.gpe = UINT32_MAX;
    }
    // The GPEs with _Lxx/_Exx methods (lid, AC and battery events on many
    // machines that don't route them through the EC).
    if ((st = uacpi_finalize_gpe_initialization()) != UACPI_STATUS_OK)
        return st;
    stage = "";
    return UACPI_STATUS_OK;
}

// ---------------------------------------------------------------------------
// Questions

struct kiln_acpi_info {
    uint32_t s5;             // \_S5 found
    uint32_t s5_a, s5_b;     // its sleep types for PM1a and PM1b
    uint32_t ssdts;          // SSDTs loaded, besides the DSDT
    uint32_t fixed_power_button, power_button_device;
    uint32_t ec, ec_data, ec_cmd, ec_gpe, ec_queries, ec_errors;
    uint32_t lid, lid_open;
    uint32_t ac, ac_online;
    uint32_t batteries;
    uint32_t notifications;
    uint32_t ecam_reads, ecam_writes, ecam_refused;
};

void kiln_acpi_info(struct kiln_acpi_info *out) {
    *out = (struct kiln_acpi_info){ 0 };
    uacpi_object *o;
    if (uacpi_eval_simple_package(UACPI_NULL, "\\_S5", &o) == UACPI_STATUS_OK) {
        uacpi_object_array a;
        uint64_t x = 0, y = 0;
        if (uacpi_object_get_package(o, &a) == UACPI_STATUS_OK && a.count >= 1) {
            uacpi_object_get_integer(a.objects[0], &x);
            if (a.count >= 2)
                uacpi_object_get_integer(a.objects[1], &y);
            out->s5 = 1, out->s5_a = (uint32_t)x, out->s5_b = (uint32_t)y;
        }
        uacpi_object_unref(o);
    }
    uacpi_table t;
    while (uacpi_table_find_nth_by_signature("SSDT", out->ssdts, &t) == UACPI_STATUS_OK) {
        uacpi_table_unref(&t);
        out->ssdts++;
    }
    out->fixed_power_button = dev.fixed_power_button;
    out->power_button_device = dev.pwrbtn != UACPI_NULL;
    out->ec = ec.present, out->ec_data = ec.data, out->ec_cmd = ec.cmd, out->ec_gpe = ec.gpe;
    out->ec_queries = ec.queries, out->ec_errors = ec.errors;
    if (dev.lid) {
        uint64_t v = 1;
        out->lid = uacpi_eval_simple_integer(dev.lid, "_LID", &v) == UACPI_STATUS_OK;
        out->lid_open = v != 0;
    }
    if (dev.ac) {
        uint64_t v = 0;
        out->ac = uacpi_eval_simple_integer(dev.ac, "_PSR", &v) == UACPI_STATUS_OK;
        out->ac_online = v != 0;
    }
    out->batteries = dev.nbat;
    out->notifications = dev.notifications;
    out->ecam_reads = dev.ecam_reads;
    out->ecam_writes = dev.ecam_writes;
    out->ecam_refused = dev.ecam_refused;
}

struct kiln_battery {
    uint32_t present;
    uint32_t unit_ma;   // capacities in mAh (rate mA) rather than mWh (mW)
    uint32_t design, full, remaining, rate, voltage;
    uint32_t state;     // bit 0 discharging, 1 charging, 2 critical
    char model[32];
};

static uint32_t item(uacpi_object_array *a, uacpi_size i) {
    uint64_t v = 0;
    if (i < a->count)
        uacpi_object_get_integer(a->objects[i], &v);
    return (uint32_t)v;
}

static void copy_string(uacpi_object_array *a, uacpi_size i, char *out, uacpi_size cap) {
    uacpi_data_view v;
    out[0] = 0;
    if (i >= a->count || uacpi_object_get_string_or_buffer(a->objects[i], &v) != UACPI_STATUS_OK)
        return;
    uacpi_size n = 0;
    for (; n < v.length && n + 1 < cap && v.const_text[n]; n++)
        out[n] = (v.const_text[n] >= 32 && v.const_text[n] < 127) ? v.const_text[n] : '?';
    out[n] = 0;
}

// Battery `i`: 1 if there is one (present), 0 if its slot is empty, and
// an error status if the firmware's methods failed.
uint32_t kiln_acpi_battery(uint32_t i, struct kiln_battery *out) {
    *out = (struct kiln_battery){ 0 };
    if (i >= dev.nbat)
        return UACPI_STATUS_NOT_FOUND;
    uacpi_namespace_node *b = dev.bat[i];
    uint32_t sta = 0;
    if (uacpi_eval_sta(b, &sta) == UACPI_STATUS_OK && !(sta & (1u << 4)))
        return 0; // the slot is there, the battery isn't
    out->present = 1;
    uacpi_object *o;
    uacpi_object_array a;
    uacpi_status st;
    // _BIX (ACPI 4+): revision first; else _BIF.
    if ((st = uacpi_eval_simple_package(b, "_BIX", &o)) == UACPI_STATUS_OK) {
        if (uacpi_object_get_package(o, &a) == UACPI_STATUS_OK) {
            out->unit_ma = item(&a, 1), out->design = item(&a, 2), out->full = item(&a, 3);
            copy_string(&a, 16, out->model, sizeof out->model);
        }
        uacpi_object_unref(o);
    } else if ((st = uacpi_eval_simple_package(b, "_BIF", &o)) == UACPI_STATUS_OK) {
        if (uacpi_object_get_package(o, &a) == UACPI_STATUS_OK) {
            out->unit_ma = item(&a, 0), out->design = item(&a, 1), out->full = item(&a, 2);
            copy_string(&a, 9, out->model, sizeof out->model);
        }
        uacpi_object_unref(o);
    } else {
        return st;
    }
    if ((st = uacpi_eval_simple_package(b, "_BST", &o)) != UACPI_STATUS_OK)
        return st;
    if (uacpi_object_get_package(o, &a) == UACPI_STATUS_OK) {
        out->state = item(&a, 0), out->rate = item(&a, 1), out->remaining = item(&a, 2), out->voltage = item(&a, 3);
    }
    uacpi_object_unref(o);
    return 1;
}

// The MCFG's first ECAM window (for the server's check that the kernel
// won't map it).
uint32_t kiln_acpi_ecam(uint64_t *out) {
    uacpi_table t;
    *out = 0;
    if (uacpi_table_find_by_signature("MCFG", &t) != UACPI_STATUS_OK)
        return UACPI_STATUS_NOT_FOUND;
    struct acpi_mcfg *m = t.ptr;
    if (m->hdr.length >= sizeof(*m) + sizeof(m->entries[0]))
        *out = m->entries[0].address;
    uacpi_table_unref(&t);
    return UACPI_STATUS_OK;
}

// Power off: \_PTS(5), then SLP_TYP from \_S5 and SLP_EN into PM1 control.
// Returns only if that didn't work.
uint32_t kiln_acpi_poweroff(void) {
    uacpi_status st = uacpi_prepare_for_sleep_state(UACPI_SLEEP_STATE_S5);
    if (st != UACPI_STATUS_OK)
        return st;
    return uacpi_enter_sleep_state(UACPI_SLEEP_STATE_S5);
}
