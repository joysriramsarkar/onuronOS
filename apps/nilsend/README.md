# NilSend — Matrix sender (NilLang)

`apps/nilsend/src/main.nil` is the native NilLang app: a small compose screen
plus one host-operation declaration.

```nil
@Native send = "matrix.send" (room, text) -> status
```

The app has **no** network code. It declares the `matrix.send` host operation;
the host decides whether that operation exists and is allowed to run. Decisions
and limits are recorded in
[`docs/adr/0014`](../../docs/adr/0014-nil-native-capabilities.md) (capability
boundary) and
[`docs/adr/0015`](../../docs/adr/0015-nilsend-packaging-and-session.md)
(packaging, session, background work).

## Try it (simulator terminal)

```text
nilsend help
nilsend login joy                 # password from ONURON_MATRIX_PASSWORD, or: login joy <password>
nilsend rooms
nilsend use !yourRoom:matrix.org
nilsend "নমস্কার OnuronOS"        # sends from the installed package if present
nilsend build                     # compile + sign a .nilax
nilsend install                   # nilpkg install + signature verify
nilsend info                      # installed version, permissions, package path
nilsend whoami | logout
```

Configuration:

| Variable | Meaning |
|---|---|
| `ONURON_MATRIX_HOMESERVER` | e.g. `https://matrix.org` (login needs it) |
| `ONURON_MATRIX_TOKEN` | access token when you do not want a saved session |
| `ONURON_MATRIX_ROOM` | room id, e.g. `!abcdef:matrix.org` |
| `ONURON_MATRIX_PASSWORD` | password for `nilsend login <user>`, keeps it out of history |

A saved session (`<storage>/etc/nilmsg-session.json`, `0600` on Unix) takes
precedence over the token environment. `nilsend logout` removes it.

## What is real, what is not

- **Real:** `@Native` parse/bytecode round-trip, capability check, host binding,
  Ed25519-signed `.nilax` build, `nilpkg` install + `verify_installed`, execution
  of the *installed* bytes with the manifest's `network` permission, password
  login, joined-room listing, real Matrix `PUT .../send/m.room.message` calls,
  and a session file with owner-only permissions. Verified against a loopback
  HTTP homeserver in `runtime/nilmsg` and `nilsim/src/nilsend.rs` tests.
- **Not yet:** release-key signing and distribution; nilrt's kernel sandbox
  (namespaces/seccomp) — the simulator runs the VM in-process after the
  signature/permission gate; E2EE, SSO, token refresh, room-name lookup, and
  rendering this app's UI in the shell.
