# Goal records and evidence

Alpha 0.2.5 preserves goal records. The periodic background job that read conversations and updated goals has
been retired. There is no replay command or background cursor to configure.

The [plan lists](one-system.md) and the Today and Schedule islands share three helpers in
[the goals module](../crates/app/src/goals/mod.rs).

- [List operations](../crates/app/src/goals/ops.rs) read saved items and handle changes to the lists.
- [Proof checks](../crates/app/src/goals/proof.rs) distinguish a claim from a result backed by evidence.
- [Settled records](../crates/app/src/goals/settled.rs) track completed work and decisions. Duplicate checks
  compare wording and version numbers so two releases can have similar descriptions.

For live work, [T3 Code threads](t3-orchestration.md) supply job progress. For scheduled work, see
[the tool reference](mcp.md).
