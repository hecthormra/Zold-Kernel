.PHONY: all build iso iso-bios iso-hybrid loader efi-loader run run-gui run-uefi test smoke shell-smoke kpkg-test loader-smoke efi-smoke usb-smoke check clean

all: build

build:
	./scripts/build.sh

iso:
	./scripts/iso.sh

iso-bios:
	./scripts/iso-bios.sh

iso-hybrid:
	./scripts/iso-hybrid.sh

loader:
	./scripts/loader-build.sh

efi-loader:
	./scripts/efi-build.sh

run:
	./scripts/run.sh

run-gui:
	./scripts/run.sh --gui

run-uefi:
	./scripts/run-uefi.sh

run-uefi-gui:
	./scripts/run-uefi.sh --gui

test:
	./scripts/test.sh

smoke:
	./scripts/smoke.sh

shell-smoke:
	./scripts/shell-smoke.sh

kpkg-test:
	./scripts/kpkg-test.sh

loader-smoke:
	./scripts/loader-smoke.sh

efi-smoke:
	./scripts/efi-smoke.sh

usb-smoke:
	./scripts/usb-smoke.sh

# Run every automated check: host unit tests, shell package-manager test,
# BIOS boot smoke, interactive shell test, independent BIOS-loader boot test,
# the real UEFI boot test under OVMF and the UHCI/HID input test.
check: test kpkg-test smoke shell-smoke loader-smoke efi-smoke usb-smoke

clean:
	cargo clean
	rm -rf build
