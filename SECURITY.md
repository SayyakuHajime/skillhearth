# Security Policy

## Supported Versions

| Version | Supported |
| --- | --- |
| `0.1.x` | Yes |

## Reporting a Vulnerability

Please **do not** open a public GitHub issue for security vulnerabilities.

Instead, report vulnerabilities privately through GitHub Security Advisories:
https://github.com/SayyakuHajime/skillhearth/security/advisories/new

Include:
- Affected version (`skillhearth --version`) and OS
- Minimal reproduction steps or proof-of-concept
- Potential impact (e.g., symlink escape, config injection, secret exposure)

We aim to acknowledge reports within 48 hours and release a fix as quickly as possible.

## Security Design Guarantees

- **Read-only session access:** All SQLite databases are opened with `SQLITE_OPEN_READ_ONLY` and `?mode=ro` URI mode using parameterized queries.
- **Non-destructive sync:** SkillHearth never deletes real skill directories or unmanaged symlinks, writes `.bak-skillhearth` backups before updating existing MCP configs, and uses atomic temp-file renames for config writes.
- **Secret redaction by default:** `skillhearth sessions export` redacts common credential patterns (`ghp_*`, `sk-*`, `AKIA*`, `AIza*`, `xox*-*`, `Bearer *`, private key blocks) unless `--no-redact` is explicitly passed.
