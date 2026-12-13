# kiln - build the UEFI loader, kernel and user programs, and run them in QEMU.
#
#   make            build build/esp/EFI/BOOT/BOOTX64.EFI
#   make run        QEMU window (framebuffer) + serial console in this terminal
#   make run-serial headless: serial console only (quit with Ctrl-A then X)
#   make test       boot headless and drive glaze through tools/qemu_test.py
#   make boot-test  boot from broken ESPs (missing/corrupt files): tools/boot_test.py
#   make kx-test    host tests of the KX format, validator and converter
#
# Add KVM=1 to run, run-serial, test or boot-test to use hardware
# virtualization (needs /dev/kvm) with the host's CPU model.

QEMU   ?= qemu-system-x86_64
MEMORY ?= 256M
KVM    ?= 0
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

USER_DIR   := user/target/x86_64-unknown-none/release
KX_TOOLS   := tools/kx/target/release
PROGRAMS   := console ping glaze filter wasm edu xhci acpi ramdisk fs nvme names init
# Programs that only run when spawned: they live in the initial ramdisk.
SPAWNED    := hello
# The initial ramdisk: a kiln volume with these programs in /bin and the
# files under initrd/ (such as /etc/init).
INITRD     := build/initrd.img
INITRD_BIN := $(SPAWNED) filter
KERNEL_ELF := kernel/target/x86_64-unknown-none/release/kiln
BOOT_EFI   := boot/target/x86_64-unknown-uefi/release/boot.efi
ESP        := build/esp
EFI        := $(ESP)/EFI/BOOT/BOOTX64.EFI

QEMU_ARGS = -machine q35 -accel $(QEMU_ACCEL) -cpu $(QEMU_CPU) -m $(MEMORY) -net none \
  -drive if=pflash,format=raw,readonly=on,file=$(OVMF_CODE) \
  -drive if=pflash,format=raw,file=build/OVMF_VARS.fd \
  -drive format=raw,file=fat:rw:$(ESP)

.PHONY: all user kernel boot run run-serial test boot-test check-ovmf clean kx-tools kx-test

all: $(EFI)

# The user programs are static position-independent executables, which
# elf2kx (tools/kx) converts to the KX images the loader hands the kernel.
kx-tools:
	cd tools/kx && cargo build --release

user: kx-tools
	cd user && cargo build --release
	mkdir -p build/kx
	for p in $(PROGRAMS) $(SPAWNED); do $(KX_TOOLS)/elf2kx $(USER_DIR)/$$p -o build/kx/$$p.kx --no-manifest || exit 1; done
	$(KX_TOOLS)/mkvol -o $(INITRD) $(foreach p,$(INITRD_BIN),build/kx/$(p).kx=/bin/$(p).kx) \
	  $(foreach f,$(shell cd initrd && find . -type f | sort),initrd/$(f:./%=%)=/$(f:./%=%))

kernel:
	cd kernel && cargo build --release

boot:
	cd boot && cargo build --release

# The ESP: the loader, plus the kernel, the boot programs and the initial
# ramdisk as files it reads at boot.
$(EFI): user kernel boot
	mkdir -p $(dir $(EFI)) $(ESP)/kiln
	cp $(BOOT_EFI) $(EFI)
	cp $(KERNEL_ELF) $(ESP)/kiln/kernel.elf
	rm -f $(ESP)/kiln/*.kx
	for p in $(PROGRAMS); do cp build/kx/$$p.kx $(ESP)/kiln/ || exit 1; done
	cp $(INITRD) $(ESP)/kiln/initrd.img

build/OVMF_VARS.fd: | check-ovmf
	mkdir -p build
	cp $(OVMF_VARS) $@

check-ovmf:
	@test -n "$(OVMF_CODE)" || { echo "OVMF not found: install it (apt install ovmf / dnf install edk2-ovmf / pacman -S edk2-ovmf) or set OVMF_CODE=... OVMF_VARS=..."; exit 1; }

run: all build/OVMF_VARS.fd
	$(QEMU) $(QEMU_ARGS) -serial stdio

run-serial: all build/OVMF_VARS.fd
	$(QEMU) $(QEMU_ARGS) -display none -serial mon:stdio

kx-test: user
	cd tools/kx && cargo test --release

# A fresh copy of the UEFI variable store each run, so tests start the same way.
# TEST_ARGS goes to the runner, e.g. make test TEST_ARGS="-k crash".

# Boots from altered copies of the ESP (missing or corrupt files).
boot-test: all | check-ovmf
	python3 tools/boot_test.py --qemu $(QEMU) --accel $(QEMU_ACCEL) --cpu $(QEMU_CPU) --memory $(MEMORY) \
	  --ovmf-code $(OVMF_CODE) --ovmf-vars $(OVMF_VARS) --esp $(ESP)

test: all kx-test boot-test | check-ovmf
	python3 tools/wat2wasm.py --check
	mkdir -p build
	cp $(OVMF_VARS) build/test-OVMF_VARS.fd
	python3 tools/qemu_test.py --qemu $(QEMU) --accel $(QEMU_ACCEL) --cpu $(QEMU_CPU) --memory $(MEMORY) \
	  --ovmf-code $(OVMF_CODE) --ovmf-vars build/test-OVMF_VARS.fd --esp $(ESP) $(TEST_ARGS)

clean:
	cd user && cargo clean
	cd kernel && cargo clean
	cd boot && cargo clean
	cd tools/kx && cargo clean
	rm -rf build
