# ADR-0002 Source grammar

An ordinary checkout named `tool.git` still runs as a local tool. A bare repository goes through Git resolution. Unprefixed names such as `prettier` and `@scope/tool` stay package names even when a similarly named directory exists. A path such as `sub/tool` is local when that directory exists.

GitLab's nested groups belong in the repository path. The GitLab shorthand produces a generic Git source so resolution and execution need no GitLab-specific branch.

Gitea and Forgejo, including Codeberg, use the final two path segments as owner and repository. The preceding URL identifies the instance and can include a port or a subpath.
