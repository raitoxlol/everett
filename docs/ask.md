# Ask several sessions one question

The API session knows how uploads are stored. The test session knows which failures it can
reproduce. The rollout session knows how to catch duplicates in production. Ask all three
whether you can ship automatic retries. Read their answers together, even if you close the
terminal before they finish.

This feature is in the source build for the next release. Run `everett ask --help` to check your binary.

## Try it offline

```bash
everett ask --demo
```

The demo sends this question to temporary Claude Code, Codex and Pi inboxes. The replies
are scripted. It needs no account, model, hooks or existing sessions.

**Can we ship automatic upload retries?**

| Session | Scripted reply |
| --- | --- |
| `claude/api` | Only if a retry cannot save the same file twice. Reuse the upload ID. |
| `codex/tests` | Test a lost response after a successful save. Assert one file and one charge. |
| `pi/rollout` | Start with one project. Track duplicate uploads before expanding. |

The demo uses the real send, pickup, reply and recovery commands. It leaves your Everett
profile alone and removes the temporary inboxes on normal exit. Use `everett ask --demo --json`
for the final result without the live display.

## Ask your own sessions

```bash
everett ask "Can we ship automatic upload retries? Name one risk and one test."
```

1. Type `/` to search by project, task, harness or ID. Press Enter to finish searching.
2. Move with the arrow keys or `j` and `k`. Toggle a session with Space. Backspace clears the
   filter and keeps your selections. You can choose up to 16 local sessions.
3. Press Enter to review **all** selected sessions. Move through them to check each exact
   address. Press `b` to go back, `q` to cancel or `a` to ask.
4. Watch the replies arrive. Press `q` to leave the display. The requests stay in their inboxes.

The picker shows recent, non-automated sessions. Use `everett --hours 168 ask "..."` to look
back a week. The default is 72 hours. Use `--dry-run` to review destinations without posting.

**What wakes up?** By default Everett writes one inbox message per session. It does not start
a provider or request a live nudge. Existing hooks or watchers may still pick up messages. If an
agent is waiting for input, have it call `everett_inbox` and answer with
`everett_send(reply_to="MESSAGE_ID", text="...")`. A bound CLI can use `everett reply MESSAGE_ID "..."`.

Add `--ping` to request a nudge on supported live sessions. This can start model turns and
incur provider charges. Check the selected transports with `--ping --dry-run` first.
Ask skips headless resumes and attached-terminal input. Targets without a supported live path
get an inbox message. If dispatch fails after the write, check the retained message ID before
trying again. A nudge alone is no evidence of pickup.

## Come back later

```bash
everett answers                    # latest question from this sender
everett answers --list             # last 20 questions with reply counts
everett answers q123456789abc --wait 30
```

Replace the example ID with the one on your receipt or in the list. Return from the same
sender in the same Everett profile. Questions asked directly from an ordinary terminal belong
to the human inbox. A bound coding session has its own history. These commands never resend
a question or mark replies read. Reading your inbox separately does not erase the answers.

| Receipt | What Everett observed |
| --- | --- |
| Queued | A local inbox accepted the request. |
| Picked up | The recipient acknowledged the original message ID. |
| Replied | A matching reply exists. Read it to judge the result. |
| Human | A person answered the request. The receipt identifies the human author. |
| Failed | No message ID was returned for this destination. |
| Unknown | Everett could not verify the evidence. Check before retrying. |

Everett reconstructs the question from retained original requests for up to seven days.
Deleting those requests can shorten that window. A removed copy shows up as `missing` while
at least one copy remains. The live nudge details are on the initial receipt. The recovered
view reports message evidence. Use `everett status MESSAGE_ID` to inspect a single request.

## Use exact destinations in a script

Copy the full addresses from `everett ls`. Explicit `--to` arguments skip the picker and
confirmation. Replace the examples, preview, then remove `--dry-run` to queue the requests.

```bash
everett ask "Which upload failure should we test first?" \
  --to local:claude/11111111-1111-4111-8111-000000000002 \
  --to local:codex/22222222-2222-4222-8222-000000000003 \
  --wait 30 --json --dry-run
```

The CLI accepts exact full session IDs and `local:HARNESS/SESSION` addresses. It validates the
whole selection before writing. Ambiguous, duplicate, self, remote and registered external
destinations are rejected. Each recipient receives the question independently. Everett
does not include the other recipients or relay their answers to one another.

- `--wait` gives the whole question one reply window of 0 to 1,800 seconds after dispatch.
  Interactive `ask` defaults to 90 seconds. JSON, redirected output and `answers` default to
  an immediate snapshot. A timeout leaves the requests available.
- Check `question_id`, `sent`, `total`, `replied`, `complete` and `timed_out`. Each result carries
  the target, state and original `message_id`. A preview has no IDs. `complete` means that
  every recipient has a matching reply. Evaluate the contents before acting.
- A valid send can still encounter an I/O error at one destination. Exit 4 signals missing
  or unverifiable delivery evidence. Inspect the results, including warnings, before
  retrying any individual request. Waiting for replies can expire with exit 0.

## From a coding agent

Use a bound local stdio connection and only the local sessions the user chose.
`everett_ask` is inbox-only. It supports `dry_run` and one shared `wait`. The two tools are
unavailable over the gateway and hosted MCP.

```json
{
  "tool": "everett_ask",
  "arguments": {
    "text": "Which upload failure should we test first?",
    "targets": ["local:claude/api", "local:codex/tests"],
    "dry_run": true
  }
}
```

Call `everett_answers` with the returned `question_id` after a real send. Omit the ID for
the latest question or pass `{"list": true}` alone to recover recent IDs. If a large reply
has `reply_omitted: true`, call `everett_status` with that row's `message_id`. If the individual
reply also exceeds the MCP limit, follow its recovery command in the same profile.

For sequential sends with a delivery mode and separate per-target waits, use
`everett_broadcast`. See [delivery policy](message-delivery.md) for single-session routing,
wake paths and remote destinations.
