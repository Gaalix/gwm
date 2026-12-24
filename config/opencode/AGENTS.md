# Global working agreement

## General-purpose skills

These come from [skills.kitlangton.com](https://skills.kitlangton.com/) and live unmodified in `~/.agents/skills`. Put local rules here, not in those files, so they can be re-downloaded cleanly by `install.sh --sync`.

| When | Skill |
| --- | --- |
| Shaping a new module, API, schema or boundary, or auditing one | `api-design` |
| Something "can't be done" because of a tool, API or library limit | `first-principles` |
| A broad question with several independent angles | `swarm` |
| Code works and should get smaller | `simplify` |
| A PR or branch needs a merge decision from the user | `pr-brief` |
| "Where are we", "catch me up", "what's left" | `catch-up` |
| Several open calls need the user's answer | `decisions` |
| Writing code against Effect v4 | `effect` |
| Writing or testing `.blood` code or `package.blood` / `workspace.blood` | `blood` |

## Local rules

- **Project skills and instructions win.** Repo-level `AGENTS.md` and project skills override global defaults. `pr-brief` explains a PR to the user; it never replaces a real review.
- **`simplify` stays in scope.** Apply it to the code the task touches. Go wider only when the user asks.
- **`pr-brief` base branch:** use the repo's default branch (`git symbolic-ref --short refs/remotes/origin/HEAD`), not a hardcoded `origin/main`.
- **`swarm` needs `agent()` and `llm()` inside `execute`.** Enabled via `experimental.codemode_agents` in `~/.config/opencode/opencode.json`. If unavailable, run the same stages with the `subagent` tool. Skip the swarm when a few files or one query answer the question.
- **`effect` is for v4 only.** Check the installed version first before loading it. The Oxlint pack it mentions is not published, so do not try to sync it.
- **`first-principles` mentions `autoresearch`,** which is not installed. Run a plain measure, change, measure loop instead.
