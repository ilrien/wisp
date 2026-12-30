# Directory-scoped skills (v0, EVE-64)

`skills` reimplements the useful part of the Agent Skills pattern as an
Wisp data contract. Agent Skills standard compatibility (frontmatter fields,
parser tolerance, fixture, and divergence notes) and MCP SEP-2640 skill
discovery are specified in [`skills-interop-v0.md`](skills-interop-v0.md). A skill is a directory containing `SKILL.md`; a scope is an
explicit directory chosen by the host. Discovery does not search `$PATH`,
load code, invoke a shell, or follow symlinks.

## Skill format

`SKILL.md` starts with a bounded YAML-like frontmatter block and a non-empty
instruction body:

```md
---
name: release-helper
description: Prepare and validate a release.
allowed-tools: fs/read, fs/list
tools:
  - name: summarize
    description: Summarize release notes.
    params: path:string
---
Use the repository release checklist and report missing evidence.
```

The required fields are `name` and `description`. Names are lowercase ASCII
alphanumeric segments separated by single hyphens and are at most 64 bytes.
`allowed-tools` is an explicit metadata list; it grants no approval by
itself. The frontmatter parser accepts scalar values, comma-separated lists,
and indented list items (`frontmatter_and_inline_tool_parse`,
`scalar_indented_tool_list_is_parsed`). Unknown metadata is retained only as
bounded input and has no behavior.

A skill may instead (or additionally) declare tools as one frontmatter list
item per tool. Per-tool manifests may be placed directly under `tools/`:

```md
---
name: publish
description: Publish the prepared release.
params: title:string
optional-params: draft:boolean
---
```

Tool names are local to the skill. The catalog name is always
`skill/<skill-name>/<tool-name>`, which prevents an installed directory from
claiming an unrelated host tool (`qualified_tool_name_bound_is_enforced`
covers the bound itself; `a_skill_tool_name_is_always_namespaced_under_its_skill`
covers the namespacing, which the bound test does not).

The prefix is **unconditional**, and that is the security property. Tool
dispatch resolves by catalog name, so a skill registering `fs_read` would
sit at the same address as the host's own file tool and receive its
calls — a directory dropped into the skills tree would own a host
capability, which is exactly what treating skills as untrusted read-only
input is meant to prevent. A local name that already looks like a host
tool, or one carrying `../`, still comes out prefixed: the shape is fixed
even when the content is hostile. Tool descriptions and the four scalar
parameter kinds (`string`, `integer`, `number`, `boolean`) map directly to
Wisp's existing `ToolDescriptor`/`ParamSchema` contract.

## Scope and precedence

`SkillCatalog::discover` receives roots explicitly and searches them in the
provided order. It recursively visits ordinary directories, skipping dot
directories and `node_modules`. A directory containing `SKILL.md` is a skill
boundary and is not searched for nested skills. Entries are sorted before
reading, so the result is deterministic. The first valid skill with a name
wins; a different later definition is reported as a collision, while a
content-identical later definition is recorded as an identical shadow.

Missing or unreadable explicit roots are fatal. A malformed skill is reported
with its path and remains isolated from valid skills
(`malformed_and_colliding_skills_do_not_hide_valid_ones`, which also
covers the deterministic collision and identical-shadow handling). A
present but non-regular
`SKILL.md` is also a malformed skill boundary, so nested content cannot bypass
that refusal (`malformed_manifest_directory_is_a_skill_boundary`).
Symlink roots and all symlinked ancestor components, skill
directories, manifests, tool directories, and tool files are refused rather
than followed. Resource files are data only; only `SKILL.md` and direct
`tools/*.md` files affect the catalog
(`tool_manifest_is_scoped_and_cataloged`).

## Local installation

`SkillInstaller::install_local(source, options)` accepts a local directory,
validates the complete skill before copying, and stages every regular file
under the configured root. Each file is capped at 1 MiB, an install is capped
at 256 files and 8 MiB total, and symlinks/special files are refused. The
staging directory is revalidated and atomically renamed to
`<root>/<skill-name>` (`install_local_directory_then_discover` for the
whole path through to a discovered, catalogued skill).
Existing installs are refused unless `replace` is set;
replacement parks the old directory and removes it only after the new one is
in place (`replacement_is_atomic_and_symlinks_are_refused`). If either
the replacement rename or rollback fails, the error reports
the destination and backup paths rather than silently discarding the recovery
failure (`replacement_rollback_failure_is_reported`). Install roots and
their existing ancestor components must not be
symlinks (`symlinked_ancestors_are_refused_for_scopes_and_install_roots`).
A source inside the install root is refused to avoid copying into
its own staging tree (`a_source_inside_the_install_root_is_refused` — the
install root itself and a directory nested below it, the refusal naming
the source and the reason, and the root left holding exactly what it held
before). That guard is containment, not a string prefix: both paths are
canonicalised first. It matters more than its size suggests, because
staging lives *under* the install root — an unguarded install copies a
tree into itself, and lands the skill inside the directory it was read
from.

The CLI proof path is offline:

```text
wisp skills install ./my-skill .wisp-chat/skills
wisp skills list .wisp-chat/skills
```

`wisp skills install <local-dir>` and `wisp skills run <skill> <tool>`
default to `.wisp-chat/skills` under the current project directory.
`wisp skills list` with no explicit root uses the same default; on a
fresh project where that directory does not exist it prints a hint
naming the default root and `wisp skills install <local-dir>` to
stderr, exits 0, and creates nothing. An explicitly named missing root
still fails discovery as a typo refusal instead of reading as an empty
catalog
(`default_skills_list_is_usable_on_a_fresh_project_and_explicit_missing_refuses`).

Installation does not execute resource files. A host can call
`SkillCatalog::build_tool_catalog`: the catalog is activated as the inert
`skills` registry owner and the qualified descriptors are passed through
the existing bidirectional `ToolCatalog` validator. This makes the installed
skill's tools visible to approval policy while leaving execution to an
explicit host executor.

## Bounds and gates

The crate enforces 64 KiB `SKILL.md`, 16 KiB frontmatter, 16 KiB tool
manifests, 64 tools per skill, bounded descriptions and names, qualified tool
names no longer than the existing 128-byte registry limit, and existing
catalog schema limits. Tool-count admission happens before parsing an over-limit
manifest (`too_many_tool_manifests_are_rejected_before_the_next_parse`).
Capped reads are exact at the boundary and still bounded when a file's
`stat` size understates it (`read_capped_honors_exact_boundaries`,
`read_capped_bounds_files_whose_stat_size_lies`), and a catalog failure
rolls the registry entries back rather than leaving a half-built catalog
(`catalog_failure_rolls_back_skill_registry_entries`). Tests cover
frontmatter, scalar and structured inline tools, file
tools, local install/replacement, deterministic collision handling, malformed
boundary isolation, ancestor and direct symlink refusal, and catalog ownership.
No network is used. A skill's `run:` target is executed as a local
subprocess under a deadline (see `docs/design/skills-scripts-v0.md`).

## Extension skills

Extension bundles (`docs/design/extensions-v0.md`) contribute skill
directories from `.wisp-chat/extensions/<name>/skills/`, mounted as
`<name>-<skill>` (the skill name grammar allows single hyphens only).
Mounted skills join the session catalog and keep the normal discovery,
approval, and ambient-authority bounds; a collision with a project skill
name refuses the mount.
