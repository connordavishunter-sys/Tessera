# kiln - build the UEFI loader, kernel and user programs, and run them in QEMU.
#
#   make            build build/esp/EFI/BOOT/BOOTX64.EFI
#   make run        QEMU window (framebuffer) + serial console in this terminal
#   make run-serial headless: serial console only (quit with Ctrl-A then X)
#   make test       boot headless and drive glaze through tools/qemu_test.py
#   make kx         build the user programs as KX images in build/kx (not yet
#                   what the kernel loads; see tools/kx)
#   make kx-test    host tests of the KX format, validator and converter

QEMU   ?= qemu-system-x86_64
MEMORY ?= 256M
# QEMU's default qemu64 CPU has NX but not SMEP or SMAP; ask for them.
QEMU_CPU ?= qemu64,+smep,+smap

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
KERNEL_ELF := kernel/target/x86_64-unknown-none/release/kiln
BOOT_EFI   := boot/target/x86_64-unknown-uefi/release/boot.efi
ESP        := build/esp
EFI        := $(ESP)/EFI/BOOT/BOOTX64.EFI

QEMU_ARGS = -machine q35 -cpu $(QEMU_CPU) -m $(MEMORY) -net none \
  -drive if=pflash,format=raw,readonly=on,file=$(OVMF_CODE) \
  -drive if=pflash,format=raw,file=build/OVMF_VARS.fd \
  -drive format=raw,file=fat:rw:$(ESP)

.PHONY: all user kernel boot run run-serial test check-ovmf clean kx kx-tools kx-test

all: $(EFI)

user:
	cd user && cargo build --release

kernel: user
	cd kernel && cargo build --release

boot: kernel
	cd boot && cargo build --release

$(EFI): boot
	mkdir -p $(dir $(EFI))
	cp $(BOOT_EFI) $(EFI)

build/OVMF_VARS.fd: | check-ovmf
	mkdir -p build
	cp $(OVMF_VARS) $@

check-ovmf:
	@test -n "$(OVMF_CODE)" || { echo "OVMF not found: install it (apt install ovmf / dnf install edk2-ovmf / pacman -S edk2-ovmf) or set OVMF_CODE=... OVMF_VARS=..."; exit 1; }

run: all build/OVMF_VARS.fd
	$(QEMU) $(QEMU_ARGS) -serial stdio

run-serial: all build/OVMF_VARS.fd
	$(QEMU) $(QEMU_ARGS) -display none -serial mon:stdio

# A fresh copy of the UEFI variable store each run, so tests start the same way.
# TEST_ARGS goes to the runner, e.g. make test TEST_ARGS="-k crash".
# KX: the user programs as static position-independent executables (in
# user/target-pie), converted by tools/kx.
PIE_DIR  := user/target-pie/x86_64-unknown-none/release
KX_TOOLS := tools/kx/target/release
PROGRAMS := console ping glaze filter wasm

kx-tools:
	cd tools/kx && cargo build --release

kx: kx-tools
	cd user && KILN_PIE=1 CARGO_TARGET_X86_64_UNKNOWN_NONE_RUSTFLAGS="-C relocation-model=pie -C code-model=small" \
	  cargo build --release --target-dir target-pie
	mkdir -p build/kx
	for p in $(PROGRAMS); do $(KX_TOOLS)/elf2kx $(PIE_DIR)/$$p -o build/kx/$$p.kx --no-manifest || exit 1; done

kx-test: kx
	cd tools/kx && cargo test --release

test: all kx-test | check-ovmf
	python3 tools/wat2wasm.py --check
	mkdir -p build
	cp $(OVMF_VARS) build/test-OVMF_VARS.fd
	python3 tools/qemu_test.py --qemu $(QEMU) --cpu $(QEMU_CPU) --memory $(MEMORY) \
	  --ovmf-code $(OVMF_CODE) --ovmf-vars build/test-OVMF_VARS.fd --esp $(ESP) $(TEST_ARGS)

clean:
	cd user && cargo clean
	cd kernel && cargo clean
	cd boot && cargo clean
	cd tools/kx && cargo clean
	rm -rf build user/target-pie
