# P5: a macOS login session without loginwindow (2026-12-04)

**Result: works, with one extra machine policy (`amfi_get_out_of_my_way=1`).** A root helper
(`tpd-session`) logs a user in through PAM and produces the session loginwindow would: audit
session, `user/<uid>` launchd domain, console user, unlocked login keychain. Run in a clone with
WindowServer and loginwindow disabled, test account `tpdtest` (uid 502).

| Step | How | Observed |
|---|---|---|
| Authenticate | OpenPAM, `/etc/pam.d/tpd` (`pam_opendirectory`, `pam_nologin`) | right password: `authenticated`; wrong: `authentication error` |
| Audit session | `setaudit_addr(AU_ASSIGN_ASID)`, flags graphic + console + authenticated | new session per login (100047, 100048, …) |
| launchd domain | `pam_launchd` in `pam_open_session` | session commands: `launchctl managername` = `Background`, `user/502` exists |
| Run as the user | exec'd agent: `setgroups`, `setgid`, `setuid` | `uid=502(tpdtest) gid=20(staff)` + groups |
| Keychain | `SecKeychainOpen` + `SecKeychainUnlock` with the PAM password; first login: `SecKeychainCreate`, default, search list | run 1 created `login.keychain-db`, run 2 unlocked it (`security show-keychain-info` succeeds) |
| Console user | configd `SCDynamicStoreSetConsoleInformation` | `State:/Users/ConsoleUser` = tpdtest/502, `LoginDone`; cleared at logout |
| Logout | stdin EOF: SIGTERM/SIGKILL to the commands' process groups, `pam_close_session` | no session commands left, console cleared |

## Findings

- **Fork after PAM crashes.** `pam_opendirectory` loads the Objective-C/Swift runtime and starts
  threads; a forked child that touches a framework dies (`objc_initializeAfterForkError`). The
  user side is therefore a fresh exec of `tpd-session --agent`; audit session and launchd
  bootstrap survive exec. The password crosses on a pipe (fd 3).
- **The console user is entitlement-gated, even for root.** configd answers
  `kSCStatusAccessError` for `State:/Users/ConsoleUser` unless the writer has
  `com.apple.SystemConfiguration.SCDynamicStore-write-access` for that key (loginwindow, logind
  and sessionlogoutd do). logind's `SASetSCDynamicStoreConsoleInformation` SPI drops the call for
  clients without `com.apple.private.logind.spi`. `IOConsoleUsers` (settable by root) is not what
  daemons read. AMFI SIGKILLs an ad-hoc binary carrying the configd entitlement unless the
  boot-arg `amfi_get_out_of_my_way=1` is set; with it, the write succeeds.
- **Daemons need Aqua-only agents.** With the console user published, audiomxd still looped
  (~62% CPU, launchd ~28%, configd ~19%) looking up `com.apple.BluetoothServices` in the user's
  domain: audioaccessoryd (`com.apple.cloudpaird`) is limited to Aqua sessions. Loading a copy as
  a Background agent stops all three (0.0% CPU). tpd-session loads such agents at login
  (`tpd-session/src/agents.rs`).
- tpd ignores SIGCHLD; the helper restores it (inherited across exec) to wait for its agent, and
  the agent ignores it again so finished commands leave no zombies.
- The golden image's account is `emiel`, not `tpd` as `docs/m0-golden.md` says; its password is
  unknown here, so tests use `tpdtest`, created in the clone with `sysadminctl`.
