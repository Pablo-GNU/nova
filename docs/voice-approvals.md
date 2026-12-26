# Voice requests and approvals

Nova can carry out everyday requests from a paired board, but holds sensitive actions for an approved phone or PC. Silence is never approval.

## What runs and what waits

| Request | Behaviour |
|---|---|
| Validated Home Assistant lights, scenes, music and volume, blinds, climate, and adding list items | Runs without a separate approval when it meets core's strict service, target and value checks. |
| Other state-changing HTTP requests, including disabling a safety automation | Held for approval. A missing or different trusted Home Assistant origin also causes writes to be held. |
| Email send, reply or delete; agent session open, send or close; immediate task runs; file send or fetch requested from a board | Held for approval. If the task or file changes after the request, it is not run. |
| Desktop control from a board | A notice asks for permission before control begins. |
| Other unsupported privileged operations | May be refused rather than offered for approval. |

Nova does not impose a volume cap; enforce any limit in Home Assistant. The everyday classification is deliberately narrower than a category name: invalid, broad or ambiguous targets and unsupported services are held. Home Assistant MCP calls outside the allowed set are refused, with guidance to request the action through HTTP.

On the phone or PC, read the notice and tap approve or deny. The board may show that it is waiting and can cancel; it cannot approve. **Voice on the board cannot approve** actions, desktop access, schedules, questions or secret proposals. Secret proposals require an eligible control's screen even when requested elsewhere. Phone or PC voice may answer some existing desktop and schedule approvals; do not assume voice is accepted for every approval.

| Limit | Effect |
|---|---|
| Held action: 1 hour | Unanswered action expires without executing. |
| Desktop request: 2 minutes | An unanswered desktop request times out; a board's request also ends with its turn. |
| Desktop permission: 30 minutes | From approval, for that requesting device and named PC only; use does not extend it. Each board session still ends with its turn. |

Desktop permission also ends when control is stopped, the requester or approver loses approval or pairing, or core restarts. It does not cover another device, PC, scheduled task or unknown origin.

Core dispatches the approved request at most once. If the answer is lost after dispatch, the result is **unknown**, not proof of failure: check the destination before deciding what to do. Nova does not automatically retry an unknown result.

## Operator controls

Run these on the core host. Use actual node IDs from the list; these names are examples.

| Command | Purpose |
|---|---|
| `nova approvals devices` | List controls and their approval authority. |
| `nova approvals allow phone` | Give an eligible paired control authority to approve. |
| `nova approvals deny phone` | Withdraw that authority. |
| `nova approvals home-assistant` | Show the trusted origin. |
| `nova approvals home-assistant http://192.0.2.10:8123` | Set the trusted origin. |
| `nova approvals home-assistant off` | Disable the trusted origin. |

Pairing a new control does not automatically make it an approver. A paired board can request ordinary work and sensitive work subject to the rules above, but an ESP32 cannot be made an approver. Existing eligible controls are initialized once; explicitly allow new phone or PC controls. See [the board guide](esp-terminal.md).
