BIN := .build/release
SHARE := $(HOME)/.tpd/share

.PHONY: build test stage

# tpdvm needs the virtualization entitlement; an ad-hoc signature is enough.
build:
	swift build -c release
	codesign --force --sign - --entitlements tpdvm.entitlements $(BIN)/tpdvm

test:
	swift test

# Copies the guest agent, guest scripts, probes, the tpd binaries (Cargo workspace one level up)
# and the xkeyboard-config database (brew install xkeyboard-config) into the folder every VM
# mounts read-only at "/Volumes/My Shared Files".
XKB := /opt/homebrew/share/X11/xkb

stage: build
	cargo build --release --manifest-path ../Cargo.toml
	mkdir -p $(SHARE)
	cp $(BIN)/tpd-guestd $(BIN)/probe-iomfb $(BIN)/probe-metal guest/install-guestd.sh guest/dev.tpd.guestd.plist guest/provision.sh guest/install-tpd.sh guest/dev.tpd.tpd.plist $(SHARE)/
	cp ../target/release/tpd ../target/release/tpd-demo-client $(SHARE)/
	test -f $(XKB)/rules/evdev
	rm -rf $(SHARE)/xkb && cp -RL $(XKB) $(SHARE)/xkb
