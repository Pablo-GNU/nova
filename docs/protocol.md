# Skill management (protocol 1.21)

These messages require negotiated minor 21 (`SKILLS_MINOR`). Older peers must not receive them.

- `control.skills.get {name?}` requests all skills without instructions when `name` is omitted, or the named skill with instructions when present. A missing skill yields an empty list.
- `control.skill.set {name, enabled}` enables or disables a skill.
- `control.skill.delete {name}` deletes a skill.
- Each request is answered by `control.skills.result {skills: [SkillInfo]}`. Set and delete return the complete list without instructions. `SkillInfo` contains `name`, `description`, `enabled`, `updated_at` (integer Unix timestamp), and optional `instructions`.

Names must contain 1–64 bytes. A result contains at most 50 skills; descriptions are at most 4096 bytes and instructions at most 8192 bytes. Invalid messages are refused.
