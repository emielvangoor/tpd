# M0: building the golden guest

The golden image is the VM every probe clones. Build it once per macOS version.

```sh
cd tpdvm
make stage                                   # build + sign tpdvm, copy guest files to ~/.tpd/share
alias tpdvm="$PWD/.build/release/tpdvm"

tpdvm ipsw                                   # latest supported restore image into ~/.tpd/ipsw
tpdvm create golden --ipsw ~/.tpd/ipsw/<file>.ipsw
```

## 1. Setup Assistant (window)

```sh
tpdvm run golden
```

- Create the local account `tpd` (admin). Skip Apple Account, Location, Analytics, Screen Time,
  Siri, FileVault.
- Shut down from the Apple menu.

## 2. Disable SIP (Recovery)

```sh
tpdvm run golden --recovery
```

- Options → Continue → log in as `tpd` → Utilities → Terminal.
- `csrutil disable`, confirm with `y` and the `tpd` password.
- Apple menu → Shut Down.

## 3. Guest agent (window, once)

```sh
tpdvm run golden
```

In the guest's Terminal:

```sh
sudo "/Volumes/My Shared Files/install-guestd.sh"
```

## 4. Provision from the host

With the VM from step 3 still running:

```sh
tpdvm exec golden -- sh "/Volumes/My Shared Files/provision.sh"
tpdvm exec golden -- csrutil status          # "System Integrity Protection status: disabled."
# Close the VM window (or Ctrl-C the run) to shut the guest down.
```

## 5. Verify clone reset

```sh
tpdvm run golden --clone --headless          # prints the clone name, e.g. golden-4f2a
tpdvm exec golden-4f2a -- touch /tmp/dirty
# Ctrl-C the run: the clone is deleted, golden is untouched.
```

## Updating the guest agent

`make stage`, then with golden running:
`tpdvm exec golden -- sh "/Volumes/My Shared Files/install-guestd.sh"`. The installer restarts
guestd as its last step, which drops that exec connection; the new agent is up a moment later.
A changed `dev.tpd.guestd.plist` only takes effect after
`sudo launchctl bootout system/dev.tpd.guestd` and a rerun of the installer in the guest.
