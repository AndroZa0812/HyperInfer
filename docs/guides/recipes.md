# Recipes

Recipes are portable YAML workflows for HyperCode. A recipe packages the
instructions for a recurring task with typed parameters, optional model and
approval overrides, the MCP servers it needs, and any sub-recipes it composes.
Run the same file locally or in CI.

Recipes live in `.hypercode/recipes/*.yaml` (or `*.yml`):

```yaml
title: PR review
description: Review a pull request with a focused checklist.
model: claude-sonnet-4
approval_mode: smart
instructions: |
  Review PR {{pr}} focusing on {{focus}}.
  Report findings grouped by severity.
parameters:
  - name: pr
    type: number
    description: Pull request number
    required: true
  - name: focus
    type: enum
    values: [security, performance, all]
    default: all
mcp_servers:
  - github
  - name: scratch-db
    transport:
      type: stdio
      command: npx
      args: ["-y", "some-mcp"]
      env:
        TOKEN: $SCRATCH_DB_TOKEN
sub_recipes:
  - recipe: lint.yaml
    parameters:
      pr: "{{pr}}"
```

## Fields

| Field | Meaning |
| --- | --- |
| `title` | Required display name. |
| `description` | Optional summary shown by `/recipe list`. |
| `model` | Optional model override for the run. |
| `approval_mode` | Optional `auto`, `smart`, `mutations`, `all`, `chat`, or `plan`. |
| `instructions` | Required prompt template (`prompt` is an alias). |
| `parameters` | Typed inputs (`params` is an alias). |
| `mcp_servers` | Names from `.hypercode/mcp.json` and/or inline server definitions. |
| `sub_recipes` | Nested recipes, run in order after the parent. |

Parameter types are `string` (default), `number`, `boolean`, and `enum` (which
requires `values`). `default` accepts any YAML scalar. Substitution is
single-pass: a parameter value containing `{{other}}` is inserted literally and
never expanded again.

## Running

```bash
hypercode run --recipe .hypercode/recipes/pr-review.yaml --param pr=42
hypercode run --recipe pr-review --param pr=42 --param focus=security
```

`--recipe` takes a path or a recipe name from `.hypercode/recipes/`. Repeat
`--param key=value` for each parameter. An explicit `--model` or `--approval`
wins over the recipe's values.

In the REPL:

```
/recipe
/recipe list
/recipe pr-review pr=42
```

## MCP servers

`mcp_servers` entries are either a name already configured in
`.hypercode/mcp.json`, or an inline object with `name` and `transport`. Inline
servers are scoped to the recipe run and are never written to disk. Referencing
a missing or disabled server is an error. Use `$ENV_VAR` values for secrets.

### Example: Linear integration

```yaml
mcp_servers:
  - name: linear
    transport:
      type: stdio
      command: npx
      args: ["-y", "@modelcontextprotocol/server-linear"]
      env:
        LINEAR_API_KEY: $LINEAR_API_KEY
        LINEAR_TEAM_ID: $LINEAR_TEAM_ID
```

See [Linear Integration](linear-integration.md) for a complete guide.

## Sub-recipes and limits

Sub-recipes run depth-first after their parent in one session. Paths are
relative to the parent recipe, must stay inside the workspace, and cycles are
rejected. Nesting is capped at 8 levels.

## Exit codes

| Code | Meaning |
| --- | --- |
| `0` | Every stage completed. |
| `1` | Runtime failure (model error, MCP connection failure, tool loop). |
| `2` | Usage or recipe error (bad CLI args, parse/schema error, missing or invalid parameter, unknown MCP server, cycle, depth exceeded). |

## Workflows

Existing `.hypercode/workflows/*.toml` templates keep working unchanged. They
are a lightweight TOML front-end over the same engine and render through
`/workflow` and the workflow API.
