# kiln - build the UEFI loader, kernel and user programs, and run them in QEMU.
#
#   make            build build/esp/EFI/BOOT/BOOTX64.EFI
#   make run        QEMU window (framebuffer) + serial console in this terminal
#   make run-serial headless: serial console only (quit with Ctrl-A then X)
#   make test       boot headless and drive glaze through tools/qemu_test.py
#   make boot-test  boot from broken ESPs (missing/corrupt files): tools/boot_test.py
#   make kx-test    the host tests: cargo test --workspace (KX, the file system, drivers' logic, the config)
#   make um         kiln as a Linux program (arch/um): kernel/target/.../kiln
#   make run-um     run it in this terminal (Ctrl-A then X quits)
#   make um-test    drive it through glaze: tools/um_test.py
#   make bochs      kiln in Bochs (tools/bochs.py): glaze in this terminal (Ctrl-] quits)
#   make bochs-debug  the same under the Bochs debugger (serial to build/bochs/serial.log)
#   make bochs-test a boot-repeat check and a smoke suite in Bochs (not part of make test)
#   make config     the build options, in a menu in the terminal
#   make xconfig    the build options in a window, with buttons for make's targets
#   make defconfig  every option back to its default
#
# The options (kiln.kconfig) are saved in .config, which this file reads:
# QEMU's memory, KVM and CPU, which programs the ESP and the initial ramdisk
# hold, and how they run. The kernel and the programs see them as constants
# (abi::config). Every make brings .config up to date with kiln.kconfig
# first, so a new option starts at its default.
#
# Add KVM=1 (or 0) to run, run-serial, test or boot-test to override the
# configured choice for one run, and MEMORY=... likewise.
#
# run and run-serial give QEMU a virtio disk, build/disk.img (DISK=...
# for another): made on first use with one kiln data partition, and kept,
# so /disk and the programs in /disk/bin are there next time.

KCONFIG := target/release/kconfig
XCONFIG := tools/xconfig/target/release/xconfig
CONFIG_GOALS := config xconfig defconfig kconfig-tool clean

# Not for the goals that make or remove .config themselves.
ifneq ($(filter-out $(CONFIG_GOALS),$(or $(MAKECMDGOALS),all)),)
-include .config
# Rewritten only when what it says changes (an option added to kiln.kconfig,
# a hand edit to tidy), so the crates don't rebuild for nothing; make then
# reads it again.
.config: FORCE | kconfig-tool
	@$(KCONFIG) olddefconfig
endif

QEMU   ?= qemu-system-x86_64
MEMORY ?= $(or $(KILN_QEMU_MEMORY),256M)
KVM    ?= $(if $(filter y,$(KILN_QEMU_KVM)),1,0)
ifeq ($(KILN_QEMU_CPU),QEMU_CPU_MAX)
QEMU_CPU ?= max
else ifeq ($(KILN_QEMU_CPU),QEMU_CPU_CUSTOM)
QEMU_CPU ?= $(KILN_QEMU_CPU_MODEL)
endif
# Under KVM, the PIC and IOAPIC are emulated in QEMU (kernel-irqchip=split)
# rather than in the host kernel. With the in-kernel irqchip, a QEMU built
# with io_uring support (as distribution packages often are) misses main-loop
# wake-ups when OVMF uses the AHCI disk: about half the boots showed no
# serial output (the guest keeps running, the output just sits in QEMU).
# The LAPIC stays in the kernel, so timing is unchanged.
ifeq ($(KVM),1)
QEMU_CPU   ?= host
QEMU_ACCEL ?= kvm,kernel-irqchip=split
else
# QEMU's default qemu64 CPU has NX but not SMEP or SMAP; ask for them.
QEMU_CPU   ?= qemu64,+smep,+smap
QEMU_ACCEL ?= tcg
endif

# OVMF (UEFI firmware for QEMU), CODE:VARS pairs for common distributions.
OVMF_PAIRS := \
  /usr/share/OVMF/OVMF_CODE_4M.fd:/usr/share/OVMF/OVMF_VARS_4M.fd \
  /usr/share/OVMF/OVMF_CODE.fd:/usr/share/OVMF/OVMF_VARS.fd \
  /usr/share/edk2/ovmf/OVMF_CODE.fd:/usr/share/edk2/ovmf/OVMF_VARS.fd \
  /usr/share/edk2/x64/OVMF_CODE.4m.fd:/usr/share/edk2/x64/OVMF_VARS.4m.fd \
  /usr/share/edk2-ovmf/x64/OVMF_CODE.fd:/usr/share/edk2-ovmf/x64/OVMF_VARS.fd \
  /usr/share/qemu/edk2-x86_64-code.fd:/usr/share/qemu/edk2-i386-vars.fd
OVMF_PAIR := $(firstword $(foreach p,$(OVMF_PAIRS),$(if $(wildcard $(firstword $(subst :, ,$(p)))),$(p))))
OVMF_CODE ?= $(word 1,$(subst :, ,$(OVMF_PAIR)))
OVMF_VARS ?= $(word 2,$(subst :, ,$(OVMF_PAIR)))

# One Cargo workspace (Cargo.toml) builds the user programs and the host
# tools, into target/; the kernel and the loader build in their own folders.
USER_DIR   := target/release
KX_TOOLS   := target/release
# Every program is built; the ESP holds the boot programs .config keeps (the
# kernel starts those, and doesn't look for the others).
PROGRAMS   := console ping glaze filter wasm edu xhci acpi ramdisk fs nvme names init rng time vblk input display net
optional    = $(if $(filter y,$(KILN_$(1))),$(2))
BOOT_PROGRAMS := console $(call optional,PROG_EDU,edu) $(call optional,PROG_XHCI,xhci) \
  $(call optional,PROG_ACPI,acpi) ramdisk fs $(call optional,PROG_NVME,nvme) names init \
  $(call optional,PROG_RNG,rng) $(call optional,PROG_VBLK,vblk) input display $(call optional,PROG_NET,net)
# Programs only spawned (by glaze), not started by init.
SPAWNED    := hello demo fonts shell term edit explorer widgets fetch tpkg permask
# Programs that use std (kstd/README.md): built from kstd/ for their own
# target, with the nightly toolchain, so only with KSTD=1.
KSTD          ?= 0
KSTD_PROGRAMS := hello-std
KSTD_TARGET   := build/kstd/target/x86_64-unknown-kiln/release
# The initial ramdisk: a kiln volume with these programs in /bin, the
# files under initrd/ (such as /etc/init) and the toolkit's fonts in
# /fonts, made for the configured size.
# Packages (server/FORMAT.md). tpkg-server is built on its own, outside the
# workspace (it uses std). The first build makes a CA for the local package
# server (server/state/, kept out of git); the image trusts it.
TPKG_SERVER := server/target/release/tpkg-server
TPKG_CA     := server/state/ca.pem
TPKG_REPO   := build/repo

INITRD     := build/initrd.img
# /etc/init: with DESKTOP_AT_BOOT, the shell's entry (initrd/etc/init.desktop)
# is added to the end.
INIT_FILE  := build/etc-init
INITRD_BIN := glaze ping filter time $(call optional,PROG_WASM,wasm) $(call optional,INITRD_HELLO,hello) shell term edit explorer tpkg permask \
  $(if $(filter 1,$(KSTD)),$(KSTD_PROGRAMS))
INITRD_FONTS := third_party/fonts/Inter-Regular.ttf=/fonts/inter.ttf third_party/fonts/JetBrainsMono-Regular.ttf=/fonts/mono.ttf
RAMDISK_BYTES = $(shell echo $$(( $(or $(KILN_RAMDISK_MIB),16) << 20 )))
KERNEL_ELF := kernel/target/x86_64-unknown-none/release/kiln
# User mode: the kernel built as a Linux program, and the boot programs it
# reads (those without devices to drive) with the initial ramdisk.
UM_KERNEL  := kernel/target/x86_64-unknown-linux-gnu/release/kiln
UM_BOOT    := build/um
UM_PROGRAMS := console ramdisk fs names init input display
BOOT_EFI   := boot/target/x86_64-unknown-uefi/release/boot.efi
ESP        := build/esp
EFI        := $(ESP)/EFI/BOOT/BOOTX64.EFI

# The disk for run and run-serial: a GPT with one kiln data partition
# (sfdisk is in util-linux).
DISK      ?= build/disk.img
DISK_SIZE ?= 64M
KILN_DATA_GUID := C4105330-E0F2-495C-B98B-C2EB6660A105

QEMU_ARGS = -machine q35 -accel $(QEMU_ACCEL) -cpu $(QEMU_CPU) -m $(MEMORY) \
  -drive if=pflash,format=raw,readonly=on,file=$(OVMF_CODE) \
  -drive if=pflash,format=raw,file=build/OVMF_VARS.fd \
  -drive format=raw,file=fat:rw:$(ESP) \
  -device virtio-rng-pci,disable-legacy=on \
  -netdev user,id=net0 -device virtio-net-pci,disable-legacy=on,netdev=net0

RUN_DISK = -drive if=none,id=disk,format=raw,file=$(DISK) \
  -device virtio-blk-pci,disable-legacy=on,drive=disk,serial=kiln-disk

.PHONY: all user kstd-programs kernel boot run run-serial test boot-test check-ovmf clean kx-tools kx-test um run-um um-test packages serve-packages \
  bochs bochs-debug bochs-test \
  config xconfig defconfig kconfig-tool config-note FORCE

all: $(EFI)

# The configuration tools: tools/config (std only) and tools/xconfig (egui).
kconfig-tool:
	@cargo build --release --quiet -p kconfig

config: kconfig-tool
	@$(KCONFIG)

xconfig:
	cd tools/xconfig && cargo build --release
	$(XCONFIG)

defconfig: kconfig-tool
	$(KCONFIG) defconfig

FORCE:

# The user programs are static position-independent executables, which
# elf2kx (tools/kx) converts to the KX images the loader hands the kernel.
kx-tools:
	cargo build --release -p kx-tools

user: kx-tools $(TPKG_CA) $(if $(filter 1,$(KSTD)),kstd-programs)
	cargo build --release --workspace
	mkdir -p build/kx
	$(if $(filter 1,$(KSTD)),,rm -f $(foreach p,$(KSTD_PROGRAMS),build/kx/$(p).kx))
	for p in $(PROGRAMS) $(SPAWNED); do $(KX_TOOLS)/elf2kx $(USER_DIR)/$$p -o build/kx/$$p.kx --no-manifest || exit 1; done
	cp initrd/etc/init $(INIT_FILE)
	$(if $(filter y,$(KILN_DESKTOP_AT_BOOT)),cat initrd/etc/init.desktop >> $(INIT_FILE))
	$(KX_TOOLS)/mkvol -o $(INITRD) --size $(RAMDISK_BYTES) $(foreach p,$(INITRD_BIN),build/kx/$(p).kx=/bin/$(p).kx) \
	  $(foreach f,$(filter-out ./etc/init ./etc/init.desktop,$(shell cd initrd && find . -type f | sort)),initrd/$(f:./%=%)=/$(f:./%=%)) $(INIT_FILE)=/etc/init $(INITRD_FONTS) \
	  $(TPKG_CA)=/etc/tpkg/ca.pem

# The programs in kstd/ (kstd/<name>, built as <name>-std), as KX images
# beside the others.
kstd-programs: kx-tools
	for p in $(KSTD_PROGRAMS); do \
	  kstd/build.sh kstd/$${p%-std} || exit 1; \
	  mkdir -p build/kx; \
	  $(KX_TOOLS)/elf2kx $(KSTD_TARGET)/$$p -o build/kx/$$p.kx --no-manifest || exit 1; \
	done

$(TPKG_SERVER): $(wildcard server/src/*.rs lib/tpk/src/*.rs lib/kx/src/*.rs) server/Cargo.toml
	cd server && cargo build --release

$(TPKG_CA): | $(TPKG_SERVER)
	$(TPKG_SERVER) init --state server/state

# Every recipe in server/recipes, built from build/kx, and the index.
packages: user $(TPKG_SERVER)
	rm -rf $(TPKG_REPO)/packages
	$(TPKG_SERVER) build --repo $(TPKG_REPO) server/recipes/*.toml
	$(TPKG_SERVER) index --repo $(TPKG_REPO)

# Serve them where make run's kiln looks (/etc/tpkg.conf): https://10.0.2.2:8443.
serve-packages: packages
	$(TPKG_SERVER) serve --repo $(TPKG_REPO) --state server/state --port 8443

kernel:
	cd kernel && cargo build --release

boot:
	cd boot && cargo build --release

# User mode (kernel/src/arch/um): the same kernel and user programs, as a
# Linux process; each task runs in a process of its own.
um: user
	cd kernel && cargo build --release --target x86_64-unknown-linux-gnu
	mkdir -p $(UM_BOOT)
	rm -f $(UM_BOOT)/*.kx
	for p in $(UM_PROGRAMS); do cp build/kx/$$p.kx $(UM_BOOT)/ || exit 1; done
	cp $(INITRD) $(UM_BOOT)/initrd.img

run-um: um
	$(UM_KERNEL) --boot $(UM_BOOT)

um-test: config-note um
	python3 tools/um_test.py --kernel $(UM_KERNEL) --boot $(UM_BOOT) $(TEST_ARGS)

# Bochs: a slower emulator whose runs repeat exactly (tools/bochs.py, and
# the README for building it). BOCHS=... for one not on PATH.
BOCHS ?= bochs
BOCHS_ARGS = --bochs $(BOCHS) --esp $(ESP) --memory $(MEMORY)

bochs: all
	python3 tools/bochs.py run $(BOCHS_ARGS)

bochs-debug: all
	python3 tools/bochs.py debug $(BOCHS_ARGS)

bochs-test: config-note all
	python3 tools/bochs.py test $(BOCHS_ARGS) $(TEST_ARGS)

# The ESP: the loader, plus the kernel, the boot programs and the initial
# ramdisk as files it reads at boot.
$(EFI): user kernel boot
	mkdir -p $(dir $(EFI)) $(ESP)/kiln
	cp $(BOOT_EFI) $(EFI)
	cp $(KERNEL_ELF) $(ESP)/kiln/kernel.elf
	rm -f $(ESP)/kiln/*.kx
	for p in $(BOOT_PROGRAMS); do cp build/kx/$$p.kx $(ESP)/kiln/ || exit 1; done
	cp $(INITRD) $(ESP)/kiln/initrd.img

build/OVMF_VARS.fd: | check-ovmf
	mkdir -p build
	cp $(OVMF_VARS) $@

check-ovmf:
	@test -n "$(OVMF_CODE)" || { echo "OVMF not found: install it (apt install ovmf / dnf install edk2-ovmf / pacman -S edk2-ovmf) or set OVMF_CODE=... OVMF_VARS=..."; exit 1; }

# QEMU_SERIAL_ONLY in .config makes run what run-serial is.
RUN_OUTPUT := $(if $(filter y,$(KILN_QEMU_SERIAL_ONLY)),-display none -serial mon:stdio,-serial stdio)

# A USB keyboard and tablet on xHCI, for the GUI (the display server's
# input: the pointer follows the host's mouse in the window).
RUN_USB = -device qemu-xhci,id=xhci,msi=off,msix=on -device usb-kbd,bus=xhci.0 -device usb-tablet,bus=xhci.0

run: all build/OVMF_VARS.fd $(DISK)
	$(QEMU) $(QEMU_ARGS) $(RUN_DISK) $(RUN_USB) $(RUN_OUTPUT)

run-serial: all build/OVMF_VARS.fd $(DISK)
	$(QEMU) $(QEMU_ARGS) $(RUN_DISK) -display none -serial mon:stdio

# Made once; delete it for a fresh, empty /disk.
$(DISK):
	mkdir -p $(dir $@)
	truncate -s $(DISK_SIZE) $@.tmp
	printf 'label: gpt\nstart=2048, type=$(KILN_DATA_GUID), name="kiln"\n' | sfdisk -q $@.tmp
	mv $@.tmp $@

kx-test: user
	cargo test --release --workspace

# The tests check the default configuration: say so if this isn't it.
config-note: kconfig-tool
	@$(KCONFIG) diff >/dev/null || { echo "note: .config isn't the defaults (make defconfig resets it); the tests expect them, and it sets:"; $(KCONFIG) diff || true; }

# A fresh copy of the UEFI variable store each run, so tests start the same way.
# TEST_ARGS goes to the runner, e.g. make test TEST_ARGS="-k crash".

# Boots from altered copies of the ESP (missing or corrupt files).
boot-test: all | check-ovmf
	python3 tools/boot_test.py --qemu $(QEMU) --accel $(QEMU_ACCEL) --cpu $(QEMU_CPU) --memory $(MEMORY) \
	  --ovmf-code $(OVMF_CODE) --ovmf-vars $(OVMF_VARS) --esp $(ESP)

test: config-note all kx-test boot-test packages | check-ovmf
	python3 tools/wat2wasm.py --check
	mkdir -p build
	cp $(OVMF_VARS) build/test-OVMF_VARS.fd
	python3 tools/qemu_test.py --qemu $(QEMU) --accel $(QEMU_ACCEL) --cpu $(QEMU_CPU) --memory $(MEMORY) \
	  --ovmf-code $(OVMF_CODE) --ovmf-vars build/test-OVMF_VARS.fd --esp $(ESP) $(TEST_ARGS)

clean:
	cargo clean
	cd kernel && cargo clean
	cd boot && cargo clean
	cd server && cargo clean
	rm -rf build
