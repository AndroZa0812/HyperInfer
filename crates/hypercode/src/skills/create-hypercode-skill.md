---
name: create-hypercode-skill
description: Author custom HyperCode skills, workflows, hooks, and gates
---

# Create a HyperCode Skill

This skill authoring guide covers the four customization layers:
skills, workflows, hooks, and gates. Author at the level that matches
the job — skills for on-demand instructions, workflows for
parameterized procedures, hooks for deterministic side effects, gates
for hard verification.

## 1. Skills

A skill is a markdown file with YAML frontmatter, stored in
`.hypercode/skills/<name>.md` (project) or `~/.hypercode/skills/`
(user):

```yaml
---
name: release-checklist
description: Steps to cut a release — load when preparing a release
---
Walk through the checklist:
1. Run the full test suite...
```

Rules of thumb:

- **name**: kebab-case, stable — it is the load key (`/skills
  release-checklist`). Project files override user files with the same
  name; both override the built-in skills bundled with the binary.
- **description**: one line, written for the *agent* — it decides when
  the skill is relevant, so say when to use it, not just what it is.
- **body**: imperative, stepwise, concrete commands and paths. Skills
  are instructions the model follows, not documentation prose.
- Prefer several small skills over one large one; a skill that is
  always relevant belongs in `.hypercode/instructions.md` instead.

Author flow: write the file → `/skills <name>` to load it → refine the
body until the agent follows it correctly.

## 2. Workflows (parameterized procedures)

For repeatable procedures with inputs, add
`.hypercode/workflows/<name>.toml`:

```toml
name = "triage-issue"
description = "Investigate and fix a tracked issue"

[[params]]
name = "issue_id"
required = true

prompt = """
Investigate issue {{issue_id}}: reproduce, identify the root cause,
implement a minimal fix, and summarize the change for a reviewer.
"""
```

Run with `/workflow triage-issue issue_id=123`. Params support defaults
(`default = "..."`); required params are validated before the prompt
renders. `{{param}}` substitution keeps the prompt out of the user's
hands — good for checklists several people share.

## 3. Hooks (deterministic side effects)

When something must *always* happen — not be modeled — use a hook.
`.hypercode/hooks/<name>.toml`:

```toml
event = "PostToolUse"
command = "cargo fmt"
matcher = "*.rs"        # optional: only when matching files changed
```

Events are case-insensitive (`PostToolUse` = `posttooluse`). Hooks run
the given shell command; exit codes are surfaced to the session. Keep
hook commands fast — they run inline in the turn.

## 4. Gates (hard verification)

Gates are checks a change must pass before it counts as done
(`.hypercode/gates.toml`):

```toml
[[gates]]
name = "clippy"
command = "cargo clippy --all-targets -- -D warnings"
timeout_secs = 180
```

Aim for two or three fast gates (format, lint, targeted tests). When a
gate fails, the session surfaces the failure and can launch a repair
turn with the failing output preloaded.

## 5. Choosing the layer

| Need | Use |
| --- | --- |
| Instructions the agent should follow on a task | skill |
| Same procedure, different inputs each time | workflow |
| Must run a command every time X happens | hook |
| Must pass before work counts as done | gate |

Everything above is plain files in git — review skills like code, and
keep them short enough that a reader (human or model) holds the whole
thing at once.
