# ADR-0037: Stable State Keys, Record v2, and App Schema Migrations

## Status
Accepted (2026-12-09)

## Context

ADR-0033 gave `alap` a versioned state record (`onuron.alap.state`, version 1)
with deterministic bytes and an atomic temp+fsync+rename write. Persistence was
still keyed by **position**: `StateId(pub u64)` was assigned in creation order
and the record stored `{ "id": 1, "value": ... }`. Three defects were visible in
`alap/src/state.rs`:

1. **Silent data corruption on app update.** If a later app version registered a
   new state *before* an existing one, every restored value shifted one cell.
   Restore only worked while the registration order never changed — a property
   no compiler, test or file format enforced.
2. **Silent `null` on unserializable initial values.** `create_state` did
   `serde_json::to_value(initial).unwrap_or(Value::Null)`: a value JSON cannot
   represent was stored as `null` and creation reported success. `State::set`
   did the same (`if let Ok(raw) = ...`, otherwise drop the assignment).
3. **No per-app schema.** The record carried `version: 1` (the *file* format)
   but nothing recorded what shape the app's own state was in, and there was no
   hook to transform old values, so the only option on a shape change was to
   refuse the file or throw the user's data away.

## Decision

### 1. The persisted identity is a caller-supplied key, not a position

```rust
let theme = store.create_named_state("settings.theme", "dark")?;
let name  = store.create_named_state("user.profile.name", String::new())?;
theme.key();     // "settings.theme"
store.get_key("user.profile.name");
store.set_key("migration.flag", serde_json::json!(true))?;
store.key_of(id);        // Option<String>
store.contains_key("settings.theme");
```

Key rule (`validate_state_key`, exported from the prelude):

- non-empty, at most `STATE_KEY_MAX_LEN = 128` **bytes**;
- ASCII only;
- one or more `.`-separated segments; every segment is non-empty and contains
  only ASCII letters, digits, `_` or `-` (no leading/trailing/doubled `.`, no
  spaces, no other punctuation);
- the `__positional.` prefix is reserved for generated positional keys
  (`StateError::ReservedKey`).

A key is permanent app data: renaming it means the saved value under the old key
becomes an unknown entry (reported, not applied). Duplicate registration is
`StateError::DuplicateKey` — never an overwrite.

`create_state(initial)` is kept for compatibility but is explicitly
**order-dependent and not for persisted data**: it derives the key
`__positional.<n>` from an independent positional counter. Named states do not
consume positional slots, so an app that mixes them still numbers its positional
cells 1, 2, 3 in creation order — the same numbering version 1 records used.

`StateId` remains an in-memory handle (dirty tracking, `get_raw`, `flush_dirty`)
and is documented as non-durable. `State<T>` now exposes `key()`.

### 2. Record format v2, with v1 read through a fixed mapping

```json
{
  "format": "onuron.alap.state",
  "version": 2,
  "schema": 3,
  "entries": [
    { "key": "settings.theme", "value": "dark" },
    { "key": "user.profile.name", "value": "Joy" }
  ]
}
```

- `entries` is an array sorted ascending by key (string order), never a map;
  `serde_json::Value::Object` is a BTreeMap, so identical state produces
  identical bytes (pretty-printed, trailing newline).
- The temp-file + `fsync` + rename + directory `fsync` + mode `0600` discipline
  of ADR-0033 is unchanged; the bytes changed, not the durability story.

Restore policy:

| Input | Outcome |
| --- | --- |
| valid v2 | apply known keys; report `restored`, `untouched`, `unknown_keys`, `schema` |
| valid v1 (`{id, value}`) | map id `n` → key `__positional.<n>`, read as **schema 0**, `report.migrated_from = Some(1)` |
| corrupt JSON / non-UTF-8 / not an object / missing `format` or `version` | `StateError::Corrupt` (store untouched) |
| other `format` | `StateError::WrongFormat` |
| version other than 1 or 2 | `StateError::UnsupportedVersion` |
| duplicate key, duplicate v1 id, invalid key | `DuplicateKey` / `DuplicateState` / `InvalidKey` (store untouched) |
| key the store does not register | applied nowhere, listed in `RestoreReport::unknown_keys` |
| schema the store cannot reach | `StateError::SchemaMismatch` (store untouched) |

Unknown keys are **reported, not dropped and not fabricated**: `restore` does
not create a cell for a key the app never declared. Unknown entries are not an
error, mirroring the existing `untouched` rule for cells a newer app build adds.
Every validation failure happens before any value changes.

### 3. App schema + an explicit migration hook

```rust
let store = StateStore::new()
    .with_schema(2)
    .with_migration(1, 2, |_from, _to, store| {
        let n = store.get_key("counter").and_then(|v| v.as_i64()).unwrap_or(0);
        store.set_key("counter", serde_json::json!(n + 100))?;
        Ok(())
    });
```

- `schema` is caller-set (`with_schema`/`set_schema`/`schema()`), written into
  every record and returned by `RestoreReport::schema`.
- `StateMigration = fn(u32, u32, &StateStore) -> Result<(), StateError>` is the
  whole framework: a plain function registered for exactly one `from → to`
  step. `restore` follows a chain of registered steps to the store's schema; a
  missing step is `SchemaMismatch { found, expected }`, never a wipe.
- Steps run **after** the record's known entries are applied, so they can read
  and rewrite cells through `get_key`/`set_key`. The store is cloned before the
  apply; if a step fails the whole restore is rolled back (values, keys, dirty
  list, invalidation counter, schema) and `MigrationFailed { from, to, reason }`
  is returned. A migration either completes or leaves the store as it was.
- There is **no automatic migration framework**: no generated code, no
  version-graph inference, no migration stored in the record. The app decides
  and registers its steps.

### 4. Serialization failure is an error, never `null`

`create_named_state`, `create_state`, `State::set` and `State::update` return
`Result<_, StateError>`. `StateError::Serialize` is returned when serde_json
cannot represent the value; `State::set` leaves the previous value in place and
marks nothing dirty.

`serde_json::to_value` is *not* sufficient on its own: it maps a non-finite
`f32`/`f64` to `Value::Null` (it does not go through the fallible number path),
so `f64::NAN` would silently become `null`. `to_state_value` therefore first
serializes the value through a private sink that rejects non-finite floats and
only then converts, so `NaN`/`±infinity` — including nested ones — are
`Serialize` errors. `unwrap_or(Value::Null)` is gone.

## Alternatives considered

- **Keep numeric ids and persist a key→id table alongside values.** Rejected:
  two places to keep in sync, and the id assignment is still order-dependent for
  any record written before the table existed.
- **Persist a JSON object `{key: value}` instead of a sorted array.** Rejected:
  the array preserves the existing "sorted entries" contract, makes key order
  explicit in the file, and leaves room for per-entry metadata (mode, timestamp)
  without a format change.
- **Auto-migrate by diffing a previous record's shape.** Rejected: there is no
  trustworthy source for "what the shape used to be" and a heuristic that
  silently rewrites user data is worse than a reported error.
- **Reset the store when the schema does not match.** Rejected: that is exactly
  the user-data loss this ADR exists to prevent.
- **Detect unserializable values by scanning for `null` after `to_value`.**
  Rejected: legitimate `None`/`null` values are indistinguishable.

## Consequences

- **Breaking API change.** `create_state`, `State::set` and `State::update`
  return `Result`. In this tree the only call sites were `alap` tests and
  `alap/src/lib.rs`; there is no production consumer yet (the shell does not
  drive `StateStore`), so the change broke nothing silently.
- New saved state is keyed and survives registration-order changes. Old v1 files
  still restore for apps that still create positional states, and the report
  says which version was migrated.
- An app that renames or removes a key keeps the old entry in the file; it is
  reported as `unknown_keys` on every restore until the record is rewritten
  without it. `save` writes only the store's live cells, so the next save drops
  it — an explicit app decision, not a silent one.
- A record with a schema the app cannot migrate is refused with a named error.
  The host must decide what to show the user (start fresh behind an explicit
  confirmation, or refuse to launch); `alap` never deletes data on its own.

## Limits (must not be claimed)

- **No automatic migration.** The app writes every step by hand and registers
  it; `alap` only chains and rolls back.
- **No cross-app isolation.** One record file belongs to one app by convention
  (the host chooses the path). The store does not namespace by app identity, so
  pointing two apps at one file would mix their keys.
- **No key deletion/rename API.** Removed cells disappear on the next `save`;
  renamed cells leave an unknown entry until then.
- **No value-size limit** is imposed here; a hostile or careless value can make
  the record large. The store bounds nothing beyond what serde_json does.
- **v1 has no schema**, so it is read as schema 0; an app that raises its schema
  above 0 must register a `0 → n` step if it still has v1 files on disk.
- **No encryption.** At-rest protection stays filesystem-level (ADR-0019).
- The positional key space is still order-dependent by design; new persisted
  state must use `create_named_state`.

## Validation

`cargo test -p alap` (34 tests in the crate plus the 2 boundary tests):

- `state::tests::creation_order_does_not_change_restored_values` — A,B,C saved,
  C,A,B restored: every value lands on its own key.
- `state::tests::v1_record_migrates_numeric_ids_to_positional_keys` — v1 ids map
  to `__positional.<id>`, restore applies, the rewrite is v2, and an unmatched
  v1 id is reported as an unknown `__positional.9` key.
- `state::tests::positional_states_use_generated_keys_and_do_not_consume_named_slots`
  — `__positional.1`/`.2` around a named cell; no slot is skipped.
- `state::tests::unknown_keys_are_reported_and_never_applied` — the known key is
  applied, the unknown key is reported and no cell is fabricated.
- `state::tests::duplicate_keys_are_rejected` — duplicate registration,
  duplicate key in a v2 record, duplicate id in a v1 record.
- `state::tests::invalid_keys_are_rejected` — empty, leading/trailing/double
  dot, space, non-ASCII, colon, reserved prefix, >128 bytes; a record with an
  invalid key is refused.
- `state::tests::non_finite_values_are_errors_and_leave_the_store_unchanged` —
  `f64::NAN` (top level and nested), `f32::INFINITY`, and non-string map keys
  are `Serialize` errors; no cell and no positional slot is consumed.
- `state::tests::set_rejects_non_finite_values_and_keeps_the_previous_value`.
- `state::tests::save_and_restore_round_trip_marks_cells_dirty` — round trip,
  dirty/invalidation, and the on-disk keys are the keys, not positions.
- `state::tests::record_is_deterministic_and_sorted_by_key` — identical state
  produces byte-identical files; entries sort by key; `schema` round-trips.
- `state::tests::restore_leaves_unrecorded_cells_alone` — newer cells keep their
  values and are counted in `untouched`.
- `state::tests::unsupported_version_is_refused_without_resetting_state`,
  `wrong_format_is_refused`, `corrupt_record_is_reported_and_never_zeroed` — the
  existing values survive every rejection, missing file is `NotFound`.
- `state::tests::schema_mismatch_without_migration_is_refused` — value stays at
  its initial state, error names both schemas.
- `state::tests::schema_migration_runs_and_persists` — the hook rewrites and
  adds cells, schema 2 is persisted, a second restore needs no migration.
- `state::tests::failed_schema_migration_rolls_back` — `MigrationFailed` and the
  applied entries are rolled back, schema and dirty list untouched.
- `state::tests::record_is_owner_only_and_stays_owner_only_on_rewrite` (Unix) —
  mode `0600` before and after replacement.
- `state::tests::reader_never_observes_a_torn_record` — 200 concurrent rewrites,
  no torn record and no temp residue.
- `tests/boundaries.rs` — `alap` still depends on no presentation, shell,
  execution or distribution crate.
