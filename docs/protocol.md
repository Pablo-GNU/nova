# Installation time zone (protocol 1.22)

These messages require negotiated minor 22 (`TIME_ZONE_MINOR`). `control.timezone.get {}` reads the setting; `control.timezone.set {setting}` changes it. Replies use `control.timezone.result`, and changes are broadcast as `control.timezone.changed`. Both contain `setting` (`auto` or an IANA name), `effective` (IANA name), `source` (`manual`, `location`, `server` or `default`), and optional IANA names `server` and `location`. Zone names are 1–64 bytes of ASCII letters, digits, `/`, `_`, `+` or `-`; the core checks that a name exists.

Automatic selection prefers the default location, then the server, then Europe/Madrid. The optional quiet snapshot `tz_posix` is at most 48 printable ASCII characters; old readers ignore it. `ScheduleNextRun.madrid` retains its wire name but contains the installation's local text; optional `time_zone` names its zone.

# Skill management (protocol 1.21)

These messages require negotiated minor 21 (`SKILLS_MINOR`). Older peers must not receive them.

- `control.skills.get {name?}` requests all skills without instructions when `name` is omitted, or the named skill with instructions when present. A missing skill yields an empty list.
- `control.skill.set {name, enabled}` enables or disables a skill.
- `control.skill.delete {name}` deletes a skill.
- Each request is answered by `control.skills.result {skills: [SkillInfo]}`. Set and delete return the complete list without instructions. `SkillInfo` contains `name`, `description`, `enabled`, `updated_at` (integer Unix timestamp), and optional `instructions`.

Names must contain 1–64 bytes. A result contains at most 50 skills; descriptions are at most 4096 bytes and instructions at most 8192 bytes. Invalid messages are refused.
