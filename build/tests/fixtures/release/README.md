# TEST-ONLY-NOT-A-RELEASE-KEY

Everything in this directory belongs to automated tests. **None of it is a
release trust anchor, and none of it may be provisioned on a device.**

* `TEST-ONLY-NOT-A-RELEASE-KEY.pub` — the matching public key, for humans.
* `trust-store/trusted/TEST-ONLY-NOT-A-RELEASE-KEY.pub` — the same public key in
  the `nilpkg` trust-store layout (`<key-dir>/trusted/*.pub`). Tests pass this
  directory explicitly with `--key-dir`; no default points at it.

There is deliberately **no private key file here**. A committed private key,
even a throwaway one, trips secret scanners and invites someone to copy the
pattern. `build/test_release_signing.py` derives the seed at runtime.

## How it was derived

The seed is deliberately deterministic so the fixture is reproducible:

```
seed = SHA-256("OnuronOS TEST-ONLY-NOT-A-RELEASE-KEY v1")
     = 63a83d861d26ae02e2bce2b359b8a05fb24c0dff932d8a2138bbdacc29997b8b
```

The public key is the Ed25519 public half of that seed:

```
7f5a9dfc6175f1e83c0b9673477499143261c80811b540f2b7f9972a105a7ab6
```

`build/test_release_signing.py` derives the seed at runtime
(`SHA-256("OnuronOS TEST-ONLY-NOT-A-RELEASE-KEY v1")`) and signs a throwaway
payload with it. The test never touches a real release key and no private key
material is committed.

## What this fixture does not prove

A real release needs an offline/HSM-held key and a trust store provisioned by a
human. Committing a test key cannot substitute for that ceremony. A device must
never trust this public key; doing so would let anyone who can read this
repository sign an update it would accept.
