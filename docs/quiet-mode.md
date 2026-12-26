# Quiet mode

Quiet mode suppresses interruptions per device while leaving Nova usable. Configure weekly schedules or switch it on manually; the two mechanisms interact.

## Rules

Schedules have a name, enabled state, weekdays, start and end times, and targets: all devices, device kinds or specific IDs. A window crossing midnight belongs to its starting day. Times use core's configured schedule time zone.

The latest matching manual change decides each device's manual state. Manual **on** persists until a later matching off, even across scheduled windows. Manual **off** returns control to schedules, but skips any window currently active for that device until that window ends. The next window applies normally. A change targeting all clears earlier manual changes. Reordering schedules preserves skips; deleting one or changing its hours clears its skips.

## Commands

Run on the core host. Replace the example device and schedule IDs with those in status.

| Command | Purpose |
|---|---|
| `nova quiet` or `nova quiet status` | Show state and schedules. |
| `nova quiet on` / `nova quiet off` | Change all devices. |
| `nova quiet on phone` / `nova quiet off phone` | Change a specific device. |
| `nova quiet schedule add --name Night --days 1,3,5 --from 00:00 --to 07:30 --devices all` | Add an enabled schedule. |
| `nova quiet schedule edit SCHEDULE_ID --to 08:00` | Change supplied fields. |
| `nova quiet schedule disable SCHEDULE_ID` / `nova quiet schedule enable SCHEDULE_ID` | Disable or enable it. |
| `nova quiet schedule remove SCHEDULE_ID` | Remove it. |

Days are 1–7, Monday to Sunday; comma-separated Spanish abbreviations also work. Targets can be comma-separated for schedule `--devices`. Use `nova quiet --json status` for machine-readable output. The app and board also have controls, and voice can turn quiet on or off.

## What remains audible

Nova still answers a direct spoken request and user-created reminders still sound. Permission requests appear silently on phone and PC. Other notices are held back: apps show the list afterwards and phones receive a summary. If a board still has a pending approval or question when quiet ends, it announces only that something is waiting on the phone.

A connected board follows core's state. Offline it evaluates its last configuration against its own clock; reconnecting restores core's authority. During the repeated autumn clock hour an offline window may last up to an hour longer. Core moves nonexistent local times to the next valid instant and uses the first occurrence of ambiguous times. See [board screen behaviour](esp-terminal.md).
