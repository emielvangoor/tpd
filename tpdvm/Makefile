BIN := .build/release
SHARE := $(HOME)/.tpd/share

.PHONY: build test stage

# tpdvm needs the virtualization entitlement; an ad-hoc signature is enough.
build:
	swift build -c release
	codesign --force --sign - --entitlements tpdvm.entitlements $(BIN)/tpdvm

test:
	swift test

# Copies the guest agent, guest scripts, probes and the tpd binaries (Cargo workspace one level up)
# into the folder every VM mounts read-only at "/Volumes/My Shared Files".
stage: build
	cargo build --release --manifest-path ../Cargo.toml
	mkdir -p $(SHARE)
	cp $(BIN)/tpd-guestd $(BIN)/probe-iomfb $(BIN)/probe-metal guest/install-guestd.sh guest/dev.tpd.guestd.plist guest/provision.sh $(SHARE)/
	cp ../target/release/tpd ../target/release/tpd-demo-client $(SHARE)/
