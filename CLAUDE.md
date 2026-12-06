@AGENTS.md

## Claude Code specifics

- Dispatch Terra, Sol, and Astra as a fresh `Agent` subagent with `subagent_type` `terra`, `sol`, or `astra` from the user-level `~/.claude/agents`, with no `model` override. `Agent.model` accepts only Claude aliases, so GPT routing comes from the agent definition.
- Dispatch Carbon and Neon through the duolane Antigravity bridge: `agy_create_session`, then `agy_send_review` with model `gemini-4-carbon` or `agy_send_message` with model `gemini-4-neon`, and `agy_get_status` with `wait_secs`. Name the worktree by absolute path; a Neon turn can edit files, so its brief forbids commits and Git changes.
- Workers have every tool, so the brief is the boundary: every brief names the role and points at [roles](instructions/roles.md), and a reviewer brief forbids edits, writing commands, and Git changes. Never use `fork` for an independent review.
- The worker's first report line is its runtime model ID, which must belong to the family in the [roles](AGENTS.md#roles) table. For agy turns, the `model` field of `agy_get_status` is the evidence; `agy_get_session` and the worker's own report are not.
- Run independent workers in the background in one message. Answer a worker's question, or confirm fixes with the same reviewer, in that worker's session (`agy_send_message` or `agy_send_review` to its session, or `SendMessage` to a GPT agent) instead of starting a new one. Every first review is a fresh agent.
- When the first choice is unavailable, use the fallback from the [roles](AGENTS.md#roles) table; when both are down, start the Claude stand-in from the roles table with the Agent tool model alias `sonnet`, `opus`, or `fable`. Never use the Codex plugin.
- Run one `make check` at a time on this laptop and give every build `CARGO_BUILD_JOBS=2`. Workers run targeted tests and clippy; the primary runs the full gate.
- Give Terra one bounded task with named files and a clear end. If Terra stops on a multi-step task once without progress, move the task to Neon at once (`agy_send_message`, model `gemini-4-neon`, effort `xhigh`) with the step list and "keep the tree compiling", so a cut turn leaves a buildable tree; after a cut turn, send "continue from where you stopped" in the same agy session.
- An agy turn ends at the bridge's cap, 1800 s by default (`duolane agy serve --max-turn-timeout-secs`, 0 for none): prebuild a new worktree (`cargo nextest run --workspace --all-targets --no-run`) before briefing Neon, send "continue" in the same session after a timeout, and rerun a timed-out review in a new session.
- A Carbon review turn may only read files inside the workspace and any shell command ends the turn: copy the diff, PR body and earlier findings into the worktree's `target/review/` and start the brief with "Use only file reads".
- If `agy_get_status` fails with "agy request failed" for a running task, the bridge restarted and lost it; resend the brief to the same session.
- Put briefs, review output, and temporary files in the session scratchpad, never under `docs/`.
- Tell reviewers and designers not to invoke review skills. A generic review skill can start a side agent the worker cannot stop; stop it with `TaskStop` and confirm the worktrees are unchanged.
