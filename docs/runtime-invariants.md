# Everett runtime invariant audit

The audited release is `v2.5.0` at `32c1b81`. This inventory follows durable state and user-facing operations. It distinguishes implementation-linked bounded checks, counterexamples, and properties awaiting a model.

| Boundary | Invariant or question | Evidence |
|---|---|---|
| T3 provider projection | An active provider link contributes exactly one row per qualifying pair. A hidden thread also contributes historical provider links so old native transcripts cannot resurrect it. | SQLite predicate proof and exhaustive nullable comparison classes in `adapters/t3code.rs`. Integration tests exercise active and hidden threads against the v1 and v2 schemas. |
| Transcript JSONL | A complete object in either byte window appears once, in order. Appends after the length snapshot do not extend the read. | Implementation-linked bounded check in `session.rs`. Input covers UTF-8, empty and invalid rows, and every byte boundary within the generated documents. |
| T3 dispatch | At most one attempt that might have reached the provider can occur per live journal key. | `inbox/t3_dispatch/model.rs` covers 780 sequences, overlapping calls, and a failed receipt write. Assumes the caller classifies a failure as retryable only when no dispatch occurred. |
| Local inbox | At the audited release, readers claimed rows before returning them. [Current local pickup](message-delivery.md#local-pickup-and-retries) flushes output first. Readers serialize pickup, but an interruption before acknowledgement can repeat the same ID. | `tests/inbox_claim.rs` covers competing CLI readers. `tests/continuation.rs` covers failed output. The inbox claim unit tests cover interrupted pickup and recovery. General crash interleavings remain unmodeled. |
| Local inbox with duplicate stored IDs | A single response contains at most one row per ID. Filters and acknowledgments use the first eligible record in file order. | Previously failed with two pending rows sharing an ID. The CLI and MCP regression exercises peek, reply filtering, message-ID pickup and the next claim. |
| MCP inbox result limit | The batch is the longest prefix that fits the exact encoded result limit. When the first row alone is too large, valid UTF-8 text can be shortened without changing acknowledgments for later rows. | Each message contributes its singleton encoding minus shared framing. The empty result, singleton and multi-message encodings have distinct framing. The size property checks the additive accounting against the full encoder over escaped text, Unicode and nested JSON. Native gateway tests exercise escaping, multibyte characters, irreducible metadata and pickup. |
| Dot webhooks | A persisted acknowledgment prevents reposting. Refresh cannot redirect a late failure onto a newer revision. | `gateway_events_model.rs` checks a real SQLite database and a controlled webhook. |
| Dot webhooks across a restart | A 2xx receipt retained in either durable store prevents a repeat of its claim after restart. | The model holds SQLite busy across the webhook success, saves the receipt in the independent filesystem journal, and reopens the database. Replays remove the receipt only after applying it. A stale receipt cannot complete a newer claim. |
| Project memory | Passing through an arbitrary number of intermediate directories preserves repository scope. A merge consumes only the facts in its own snapshot. | Directory-depth property covers 0 through 24. Concurrent merge has regression coverage, with a formal interleaving model still open. |
| Event state | Rewriting a timestamp through JSON preserves its bits, and repeated events of the same kind preserve the start time. | `tests/events.rs` checks 65 consecutive binary64 timestamps around the historical failures. |
| Recipient resolution | A matching exact identifier wins before lower-priority names. An ambiguous match must fail closed in its own tier. | Generated exact ID, prefix, title, card and project tier counts in both input orders. T3 aliases and Hermes profile rules retain separate integration cases. |
| Account and relay delivery | An identity may act only within its owner, inbox, and device scope. Retry and replay preserve authority, recipient and dispatch identity. | Integration fixtures and selected ownership models exist. Complete operation-by-operation verification across Rust and Worker state remains open. |
| Storage | Readers see complete documents after replacement. A failed write cannot expose a partial credential or widen its mode. | Existing private-write ratchet and failure fixtures. Full reasoning for power loss, symlinks, locks and multi-file updates remains open. |
| Subprocesses and time | A timeout bounds the lifetime of work. Output and stdin cannot block timeout enforcement. | Existing burst-output and stdin tests. Child process-tree, inherited descriptor and clock models remain open. |
| Transcript adapters | Listing never writes to provider stores. Adding one malformed record cannot make an unrelated session disappear. | Per-adapter fixtures and read-only T3 database byte comparison. Cross-adapter corruption and rotation remain open. |
| Inbox replies and hops | A reply can acknowledge only a request in the caller's inbox. Forwarding preserves the greatest recorded hop count. | Existing reply-boundary and relay provenance tests. There is no full state model covering local and remote forwarding together. |
| Receipt retirement | Compaction forgets a dispatch receipt only after the corresponding inbox record has been durably retired. | `inbox/t3_dispatch.rs::forget_retired_dispatches` and compaction fixtures. Interleavings with crash and mailbox replacement remain open. |
| Cards and skills | A card cannot exceed its supported output budget or silently overwrite a user-authored card. A skill resolves within the configured project or home. | Existing card, skills, and hooks fixtures. Idempotence under interleaved hook runs and containment across renamed paths remain open. |
| CLI and MCP launch | Dry-run does not perform provider work. Approval binds to the chosen provider and workspace before launching. | Existing CLI dry-run, native-start and control tests. No exhaustive launch and cancellation model. |
| Install and schedule | A failed install preserves the previous executable and registrations. Repeating a successful install converges on the same state. | Existing installer, hook migration and schedule tests. Full crash and rollback coverage remains open. |
| Transport and envelope | Messages are bound to an authenticated sender and recipient. Unrelated receipt failures cannot misattribute delivery to another request. | Existing relay wire fixtures and sender-status regressions. No composed model for every transport and retry policy. |

## Dispatch proof obligations

An immediate SQLite transaction and the primary key on target and message ID serialize reservation. Once reserved, the key blocks all other attempts until a failure known to have happened before dispatch releases it. A confirmed or uncertain attempt leaves the key reserved or confirmed. Induction over attempts then preserves the at-most-one property for a live key, provided the transaction commits before the provider call and no concurrent operation forgets the live key. The model checks the production code against those transitions. It does not prove the independent retirement algorithm or the provider's failure classification.

A stronger promise that every dispatch will eventually yield a reusable receipt is false. When the provider confirms but SQLite rejects persisting the receipt, the key stays reserved and the next call refuses to send again. This failure trades automatic recovery for avoiding a duplicate.

## Encoded inbox size

Let `H` be the framing for a nonempty batch, `S` the separator contribution
in the two wire representations, and `L(m)` the encoded contribution of one
message at its fixed nesting depth. A nonempty batch has size
`H + sum(L(m)) + (n - 1)S`. The difference `2 * size([null]) - size([null, null])`
recovers `H - S` using the same production encoder. Adding one singleton
encoding minus that value adds exactly `L(m) + S`. The accumulator therefore
matches the encoded size after every append. The check exercises this identity
against the actual serializer and detects substituting empty-array framing.

## Webhook recovery boundary

The filesystem journal handles the observed SQLite-writer failure. A restart after the service has acted but before Everett durably records the acknowledgment can still produce a retry. This includes simultaneous failure of both durable paths. The event ID stays stable across attempts so a receiver can deduplicate it. Replaying the journal is idempotent because its update requires both the original claim and an unfinished row.

## Historical coverage

`scripts/audit-regression-history.py` reads Git history and emits a tab-separated list of potential fixes, files changed under test paths, and manually identified property checks. Test-path changes are leads for review. They do not establish that a test would catch the original bug. A title-based inventory can miss bug fixes and include non-bug commits.

Use the [runtime invariant verification skill](../.agents/skills/verify-runtime-invariants/SKILL.md) to run the model and historical-variant checks.
