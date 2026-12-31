# Test data

Public tests generate their inputs (synthetic star fields from `unisolver-synth`)
or use the databases bundled with the Flutter plugin, so they run on a clean clone.

`narrow/` holds two real 0.18° frames for the narrow-field engine's regression test
(`crates/unisolver-core/tests/narrow_dss2_test.rs`): the centroids unisolver extracts from the
central 576×432 px of a DSS2 Red cutout, and the stars of the narrow-field package that the
engine's searches near it read. Sources and attribution: `THIRD_PARTY_LICENSES.md`.

Maintainers additionally link a private corpus of real captures at
`testdata/private/` (not part of this repository). Tests that need it print a
`skipped: ...` line and pass when it is absent.
