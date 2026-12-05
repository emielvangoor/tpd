# tpd development. tpd takes over the display, so it only ever runs inside a macOS guest VM; these
# targets drive that guest (the one `make up`/`make guest` started, named in ~/.tpd/guest).
#
#   make setup      once: Homebrew packages, xkbcommon, waypipe, build, Linux VM image
#   make up         start a guest that boots into tpd, wired to the Linux VM (nested Hyprland)
#   make user       create a test account in the guest (ACCOUNT=tpdtest PASSWORD=tpd-login-2026)
#   make desktop    switch the guest back to the macOS desktop (make boot returns to tpd)
#   make now        hand the guest's running macOS desktop to tpd until its next reboot
#   make stop       stop the Linux VM and the guest
#
# `make help` lists everything.

TPDVM := tpdvm/.build/release/tpdvm
TPD_LINUX := target/release/tpd-linux
SHARE := /Volumes/My Shared Files
GUEST = $(shell cat $(HOME)/.tpd/guest 2>/dev/null)
ACCOUNT ?= tpdtest
PASSWORD ?= tpd-login-2026
APP ?= ghostty

export PATH := $(HOME)/.cargo/bin:$(PATH)

.PHONY: help setup build check up guest linux window host-install host-uninstall linux-update linux-image deploy user boot desktop now reboot app log status stop require-guest

help:
	@echo "make setup         install dependencies, build, create the Linux VM image (once)"
	@echo "make build         build everything and stage it for guests"
	@echo "make check         clippy and all tests"
	@echo "make up            guest + Linux VM: tpd's login screen in a VM window"
	@echo "make guest         only start a guest with tpd"
	@echo "make linux         (re)wire the Linux VM to the running guest; restarts tpd"
	@echo "make window        the Linux VM on a display in a viewer window, Hyprland on it (copy-free path)"
	@echo "make host-install  install tpd on this Mac (SIP off); then 'sudo tpd-now' hands it to tpd"
	@echo "make host-uninstall remove everything host-install put on this Mac (SIP stays as it is)"
	@echo "make linux-update  upgrade the VM's GPU drivers and Hyprland in place (keeps everything)"
	@echo "make linux-image   rebuild the VM's system disk (home.img and your Nix packages stay)"
	@echo "make deploy        build and install into the running guest; restarts tpd"
	@echo "make user          create ACCOUNT/PASSWORD in the guest ($(ACCOUNT) / $(PASSWORD))"
	@echo "make boot          guest boots straight into tpd again after make desktop, reboot"
	@echo "make desktop       guest boots into the macOS desktop again (takeover off), reboot"
	@echo "make now           tpd now: the guest's macOS desktop goes, tpd takes the display"
	@echo "make app APP=...   start a Linux app in the session's Hyprland (default: ghostty)"
	@echo "make log           follow tpd's log in the guest"
	@echo "make status        guest, Linux VM and tpd state"
	@echo "make stop          stop the Linux VM and the guest"

setup:
	brew install libkrunfw zig e2fsprogs meson ninja pkgconf bison cmake xkeyboard-config \
		vulkan-loader llvm libclc spirv-llvm-translator
	scripts/build-xkbcommon.sh
	scripts/build-waypipe.sh
	scripts/build-kosmickrisp.sh
	scripts/build-libkrun.sh
	$(MAKE) build
	test -f $(HOME)/.tpd/linux/root.img || $(TPD_LINUX) create

build:
	$(MAKE) -C tpdvm stage

check:
	cargo clippy --release --all-targets
	cargo test

up: guest linux
	@echo "tpd is up in $(GUEST): log in in the VM window (make user creates a test account)"

guest:
	scripts/dev-guest.sh

linux: require-guest
	scripts/dev-linux.sh $(GUEST)

window: build
	scripts/linux-window.sh

# Stage 4: tpd on this Mac itself (scripts/host-install.sh); `sudo tpd-now` starts it.
host-install:
	scripts/host-install.sh

host-uninstall:
	sudo sh tpdvm/guest/uninstall-tpd.sh

# The guest scripts come from the repo at every boot (tpd-linux/guest, shared at /tpd); the GPU
# drivers and Hyprland are upgraded in place from its flake.
linux-update: build
	scripts/dev-linux.sh stop
	$(TPD_LINUX) update
	@echo "Linux VM updated (make linux or make window starts it)"

# A new system disk (Alpine, Nix, GPU drivers, Hyprland). /home/tpd is on home.img, which stays;
# the first boot installs your Nix packages again from the list kept there.
linux-image: build
	scripts/dev-linux.sh stop
	rm -f $(HOME)/.tpd/linux/root.img
	$(TPD_LINUX) create
	@echo "Linux VM image rebuilt (make linux starts it for the guest)"

# Keeps the takeover setting: install-tpd.sh reinstalls the job without RunAtLoad.
deploy: build require-guest
	$(TPDVM) exec $(GUEST) -- sh -c 'sh "$(SHARE)/install-tpd.sh" >/dev/null; \
		if launchctl print-disabled system | grep -q "WindowServer.* => disabled"; then sh "$(SHARE)/takeover.sh" on >/dev/null; fi; \
		launchctl kickstart -k system/dev.tpd.tpd'
	@echo "deployed to $(GUEST); tpd restarted (make linux rewires the Linux VM)"

user: require-guest
	$(TPDVM) exec $(GUEST) -- sysadminctl -addUser $(ACCOUNT) -password "$(PASSWORD)"

boot: require-guest
	$(TPDVM) exec $(GUEST) -- sh "$(SHARE)/takeover.sh" on
	$(MAKE) reboot
	scripts/dev-linux.sh $(GUEST)

desktop: require-guest
	$(TPDVM) exec $(GUEST) -- sh "$(SHARE)/takeover.sh" off
	$(MAKE) reboot

# The one-shot takeover (tpdvm/guest/tpd-now.sh); a reboot returns the guest to its desktop.
now: require-guest
	$(TPDVM) exec $(GUEST) -- /usr/local/bin/tpd-now

reboot: require-guest
	$(TPDVM) exec $(GUEST) -- sh -c '(sleep 1; reboot) >/dev/null 2>&1 &'
	@sleep 30; for i in $$(seq 1 60); do $(TPDVM) exec $(GUEST) -- true 2>/dev/null && break; sleep 5; done
	@echo "$(GUEST) rebooted"

# Into the session's Hyprland: hyprctl's first live instance (a crashed one leaves its directory).
app:
	$(TPD_LINUX) exec "hyprctl -i 0 dispatch 'hl.dsp.exec_cmd(\"$(APP)\")'"

log: require-guest
	$(TPDVM) exec $(GUEST) -- tail -f /var/log/tpd.log

status:
	@echo "guest: $(or $(GUEST),none)"
	@pgrep -f "tpd-linux run" >/dev/null && echo "Linux VM: running" || echo "Linux VM: stopped"
	@[ -z "$(GUEST)" ] || $(TPDVM) exec $(GUEST) -- sh -c 'pgrep -x tpd >/dev/null && echo "tpd: running" || echo "tpd: stopped"; \
		ps -axo args= | sed -n "s|^/usr/local/bin/tpd-session \([^-][^ ]*\)$$|session: \1|p"' 2>/dev/null || echo "guest: not reachable"

# A guest without loginwindow ignores the shutdown request; tpdvm powers it off after 20 s.
stop:
	scripts/dev-linux.sh stop
	@if [ -f $(HOME)/.tpd/guest.pid ]; then \
		pid=$$(cat $(HOME)/.tpd/guest.pid); kill -INT $$pid 2>/dev/null || true; \
		echo "stopping $(GUEST) (up to 20 s)"; \
		while kill -0 $$pid 2>/dev/null; do sleep 1; done; \
	fi
	@rm -f $(HOME)/.tpd/guest $(HOME)/.tpd/guest.pid
	@echo "stopped"

require-guest:
	@[ -n "$(GUEST)" ] || { echo "no guest: run make up (or make guest) first" >&2; exit 1; }
