# nova-control — Design: voice/text control surfaces

> Status: **draft for review, user decisions applied** · Language: English (user quotes stay in Spanish) · Builds on [phase-1.md](phase-1.md) (§4 pairing, §5 identity, §6 wire protocol). Phases 2–4 are built; phase 5 starts with Windows text (§17). Except where explicitly described as built, the detailed protocol, voice, policy and avatar mechanisms below are proposals, not existing capabilities.

## 1. Requirements (user, verbatim)

The user's words are authoritative; this document interprets them, never replaces them. Source: `odd/tasks/phase-1.md` log entries L6, L8, L9, L11 (2026-12-14).

**L6, the component** (new component; design was pending at the time):

> no se llama jarvis, era un simil con la pelicula de Ironman para que me entiendas, se tiene que llamar nova-control y su orden para levantarlo sera "hola nova", "hey nova", "oye nova"... la idea es que el sea el que me permita mediante voz (o texto) hablar con nova-core y poder hacer lo que pida. enviara el audio a nova-core, se transcribira y usara gentle-shell saber que hacer y como, enviarlo al equipo solicitado, algo que puede responderme el, etc.. sera el que me de la respuesta en audio (o texto), me notificara cuando un agente termine (por ejemplo si le pido "oye nova, manda a gentle-shell en linux-1 abrir el proyecto xxx y vamos a hablar sobre como vamos a hacer esta feature..." y asi arranca todo el ciclo que gentle-shell lleva para esto. ademas, tengo idea tambien de tener otro "nova-control" corriendo en un ESP el dia de mañana, por lo que debemos desarrollar esto de manera tal que me permita hacer mas de un control pero compartiendo funcionalidades, hay que pegarle una pensada pero buena para no dejar flecos.

**L6, authentication**:

> la misma logica, en nova-core puedo habilitar que nova-client quiero autorizar.

**L6, process model**:

> es una app aparte como te he explicado.

**L6, wire compatibility** (supersedes the strict unknown-field rejection of commit ff58dfa):

> Tolerante + versión menor

**L8, speech providers, avatar, ESP32 screen** (answer to "STT/TTS"):

> me gustaria que sea configurable, podemos tener un fallback pero no es algo obligatorio. lo que quiero es que pueda tenerse, o bien en local, o bien configurar alguno. incluso el propio sistema puede montarlo y configurarlo si asi se le pide. un detalle, como bien te he dicho quiero que tenga una animación y eso deberia de poder ser configurable, que alguien pueda subir su "avatar" para que se le pueda cambiar. que haya algo generico, como una carita en pixels, pero que sea totalmente configurable si se quiere cambiar. esto tendra expresiones, animaciones cuando haya movimiento, etc.. y sera comun para todos los control. el ESP-32 puede que lleve pantalla o no, por lo que si lleva pantalla debera utilizarlo. igual esto complica el desarrollo, pero no hay que dejarlo fuera, debera tenerse en cuenta. eso si, ahora mismo no dispongo de un ESP-32 para poder probarlo, pero.. debera de tenerse en cuenta.

**L8, brain**:

> Sí, gentle-shell en el core

**L8, voice safety**:

> Confirmar acciones destructivas

**L8, notifications** (the user did not understand the first question; clarified in L9):

> no entiendo esta pregunta.

**L9, notifications and presence**:

> esto normalmente lo tengo en el mismo sitio, pero claro, lo pondre en mas sitios de la casa. asi que seguramente lo hara en el ultimo desde el que hable, pero.. si cambio de habitacion y le digo "oye nova, ahora estoy aqui" deberia de identificar que he cambiado de lugar y contestar en el.

**L11, form answers** (answers to the open questions of the previous draft; quotes verbatim, the rest as recorded in the log):

| Topic | Answer |
|-------|--------|
| Homelab hardware | "es justo ese hardware de ejemplo, intel i5-8500 y 16 GB de ram."; no GPU ("no tengo GPU no") |
| First speech provider | Local: faster-whisper + Piper on CPU |
| Voice language | es-ES (Español de España) |
| Wake words | "oye nova" |
| Follow-up window | Yes, ~8 s listening window, avatar shows that it listens |
| Other surfaces | Mirror silently |
| Notification privacy | Short ("terminó la tarea en linux-1"), detail on request |
| Quiet hours | None |
| Voice shell commands | Confirm everything that is not read-only or on a trusted list |
| Summaries | By the nova agent with the model |
| Phrases | Leave a session: "nova, salí" / "nova, volvé"; change place: "oye nova, ahora estoy aquí"; cancel: "nova, para" / "nova, cancela"; talk to nova without leaving the session: "nova, aparte, …" |
| PC UI | Tauri |
| ESP32 firmware | Rust on ESP-IDF |
| Notes | None |

**S1, core and control**:

> nova-core es el cerebro. nova-control es la aplicacion que habla con nova-core. para que me entiendas, nova-control seria como un teclado, un raton y una pantalla. el cerebro pensante se encuentra en nova-core.

**S2, thin clients**:

> siempre la idea ha sido el enviar el fichero de audio a control y que el se encargue del proceso de transcribir, en el caso inverso, que tenga que darme audio, pasa lo mismo. no sera ni la aplicacion de windows ni el ESP el responsable de generar el audio. en cuanto a las imagenes de las acciones, pasa lo mismo. en el ESP por ejemplo no existe modo chat de texto, es siempre por voz.

**S5, tray and desktop avatar**:

> aqui viene lo bonito, quiero icono en la bandeja (y la vista tambien claro), pero si cierro la vista, la app no cierra, se manda a la bandeja. clic derecho en la bandeja sera la que cierra la app cuando le de a "Cerrar app". tambien me gustaria tener el muñeco en el escritorio, como lo hace los asistentes de otros clientes de IA. y que tengo movimiento, etc. al hacerle clic mostrara una nube (como la del los comics para decir algo) con el mensaje y un input para escribir, o las opciones para atender, etc. hay que pensarlo pero se que puedes hacerlo.

**S6, speech and wake word**:

> creo que en el homelab, es donde procede. lo que no se es como esto afectara al "oye Nova", "hola nova", etc... igual eso tiene que ser en local (el ESP creo que tambien podra hacerlo) y cuando se ha activado entonces se manda el siguiente audio al homelab, no crees? el TTS si que tiene que estar en homelab si o si, tanto windows como ESP.

### 1.1 Requirement coverage

| Requirement | Where addressed |
|-------------|-----------------|
| Wake phrase "oye nova"; voice or text | §6.1, §11.3, §11.4 |
| Audio goes to nova-core, is transcribed, gentle-shell decides what to do and where | §6, §9 |
| Reply by audio or text; notification when an agent finishes | §6.5, §6.6 |
| "manda a gentle-shell en linux-1 abrir el proyecto xxx y vamos a hablar sobre..." | §6.4, §7 |
| More than one control (ESP32 later) sharing functionality | §3, §4, §5.3 |
| Same pairing logic, authorization enabled in nova-core | §4 |
| Separate app | §3.1 |
| STT/TTS configurable, local or external, optional fallback, agent can set it up | §9 |
| Configurable avatar, generic pixel face, expressions and animations, common to all controls | §10 |
| ESP32 with or without screen, not testable now but must be accounted for | §5.3, §11.4, §14 |
| Brain = gentle-shell on core | §6.3 |
| Confirm destructive actions | §8 |
| Reply on the last surface used; "ahora estoy aquí" moves it | §6.5 |
| Tolerant + minor version wire policy | §5.1 |
| S1–S3: core brain, thin clients and mixed rendering | §3.1–§3.3, §6.3 |
| S4: Windows text v1, voice v2 | §17 |
| S5: tray, desktop avatar and comic bubble | §18 |
| S6: local wake word, homelab STT/TTS, post-activation audio | §3.1, §6.1, §9 |
| S7: only gentle-shell-server sessions | §3.1, §6.3 |

## 2. Summary, goals, non-goals

**Summary**

- `nova-control` is a family of thin **surfaces** (PC app now, ESP32 later) through which the user talks to nova-core by voice or text.
- A surface does only I/O: wake word, mic/speaker, text box/screen/LEDs, avatar rendering. Everything else (transcription, understanding, acting, speaking, notifications, safety policy) lives in nova-core.
- A control is a paired identity with role `control`, enrolled with the same pairing flow as `nova-client` (phase-1 §4) and carried in the certificate.
- The brain is one persistent gentle-shell (Pi) session on core, using core's MCP tools (phase 2) and able to open and drive gentle-shell sessions on nodes (phase 3).
- Conversation focus and presence belong to the user, not to a device.

### Goals

| # | Goal |
|---|------|
| NG1 | One control protocol shared by all surfaces, with capabilities declared at `hello`; adding a surface type needs no core change. |
| NG2 | Nothing leaves the device before the local wake word (or an explicit text submit). |
| NG3 | The user can talk to the nova agent, or be attached to a remote gentle-shell session, and leave that session by voice. |
| NG4 | Replies and "agent finished" notifications reach the user on the surface where they are (§6.5). |
| NG5 | Destructive actions requested by voice or text are confirmed, enforced in core, never by prompt alone (§8). |
| NG6 | Speech providers are configurable and pluggable (local or external, optional fallback). |
| NG7 | A common, user-replaceable avatar with states, expressions and motion, rendered per surface (§10). |
| NG8 | A screenless, low-memory ESP32 is a supported surface class, designed now and built later. |
| NG9 | Wire evolution without lockstep upgrades: tolerant parsing + negotiated minor version (§5.1). |

### Non-goals

| Not in scope | Note |
|--------------|------|
| Speaker identification / voiceprint | One operator; confirmation and revocation are the defenses (§12). |
| Wake word or STT running only on core | Violates NG2. |
| Local (on-device) STT/intent on ESP32 | Possible later as an offline degrade, not designed here (§13). |
| Multi-user households | Schema carries a `user_id` (default `operator`); behavior is single-user. |
| Web UI, mobile app | Same as phase 1; a mobile surface would be one more `nova-control` app. |
| Controls acting as nodes or the reverse | Roles are disjoint (§4.2). |
| Video, camera, computer use | Phase 5 territory. |
| ESP32 firmware OTA | Not designed; listed as open question OQC9. |

## 3. Architecture and components

### 3.1 Decisions agreed with the user

| ID | Decision |
|----|----------|
| ND1 | `nova-control` is a **separate app per surface** (PC now, ESP32 later), never part of `nova-client` ("es una app aparte"). A PC can run both, with separate identities. |
| ND2 | **Surfaces are thin; all intelligence lives in nova-core.** Sharing between controls happens in three places only: (a) the **control protocol** in `nova-proto` with capabilities declared at `hello`; (b) **core services** (conversation, speech, policy, notifications, avatar); (c) **identity** (§4). |
| ND3 | Wake word runs **on the device**; no audio streams before it. |
| ND4 | Audio travels in **binary WebSocket frames** with a stream id (no base64). |
| ND5 | Speech provider is **configurable and pluggable**; fallback optional. |
| ND6 | The brain is a **persistent gentle-shell (Pi) session on nova-core** ("Sí, gentle-shell en el core"). |
| ND7 | **Focus belongs to the user**; presence follows the last surface used or an explicit "ahora estoy aquí". |
| ND8 | **Destructive actions need confirmation**, enforced by a policy engine in core. |
| ND9 | Same pairing flow as nova-client; approved with role `control`, carried in the cert and stored in core. |
| ND10 | The avatar is common to all controls: core sends abstract events, never pixels. |
| ND11 | Wire policy "Tolerante + versión menor" (§5.1). |
| ND33 | L107 / S2: Windows and ESP are thin clients: audio goes to control/core for STT; core generates TTS and action images. ESP interaction is voice-only, not text chat. |
| ND34 | L108 / S3: mixed rendering: core generates replies, speech and action images; clients render structured text, options and buttons and animate local avatar frames from state messages. All clients get the same message set. |
| ND35 | L110 / S7: only `gentle-shell-server` sessions are controlled. |
| ND36 | L115 / S1: nova-control is keyboard, mouse and screen; the thinking brain is nova-core. |
| ND37 | S5: closing the window hides it to the tray; only the tray's “Cerrar app” quits. A desktop avatar opens a comic bubble for messages, replies and attention. |
| ND38 | S6: STT and TTS run on the homelab; wake word is local on each device, including ESP, and only post-activation audio is sent. |

### 3.2 Component view

This diagram combines built foundations with proposed control services. The built brain is full Gentle Shell in RPC mode inside nova-core (`nova-core brain`), with nova MCP tools; the session bridge is phase 3 and the attention queue is phase 4. See [phase 2](../../odd/tasks/phase-2.md), [phase 3](../../odd/tasks/phase-3.md) and [phase 4](../../odd/tasks/phase-4.md). The control gateway conversation branch and push are not yet built (§17).

```mermaid
flowchart LR
    subgraph Surfaces["nova-control surfaces (role control)"]
        PC["PC app (Windows, win-desktop)<br/>mic, speaker, window, avatar"]
        E1["ESP32 + screen<br/>(later)"]
        E2["ESP32 screenless<br/>(later) LEDs"]
    end
    subgraph Core["nova-core (homelab)"]
        GW["Control gateway<br/>(mTLS WS, role ACL)"]
        CONV["Conversation service<br/>router, focus, presence"]
        SP["Speech service<br/>STT / TTS providers"]
        POL["Policy engine<br/>confirmation"]
        NOT["Attention queue (phase 4)"]
        AV["Avatar service"]
        BR["Brain adapter<br/>Pi RPC"]
        BRIDGE["Session bridge (phase 3)"]
        MCP["nova MCP tools (phases 2–4)"]
        REG["Registry / CA / audit (phase 1)"]
    end
    NA["nova agent<br/>gentle-shell session on core"]
    RS["gentle-shell session<br/>on linux-1"]
    NODE["nova-client nodes"]
    PC & E1 & E2 -- "mTLS WebSocket<br/>JSON + binary audio" --> GW
    GW --> CONV
    CONV --> SP
    CONV --> POL
    CONV --> BR --> NA
    NA --> MCP --> POL
    MCP --> REG --> NODE
    MCP --> BRIDGE --> NODE --> RS
    BRIDGE --> NOT
    NOT --> CONV
    AV --> GW
```

### 3.3 What lives where

| Concern | Surface | nova-core |
|---------|---------|-----------|
| Wake word | Yes (model on device) | Receives `control.wake`, arbitrates (§6.1) |
| Mic capture, VAD for pre-roll only | Yes | End-of-speech decision (endpointing) |
| STT | No | Speech service → provider |
| Understanding, tool use | No | Brain (nova agent) |
| TTS | Playback only | Speech service → provider; streams audio |
| Text input/output | Text box / screen | Same pipeline as voice |
| Avatar | Renders from baked assets + abstract events | Chooses package/variant, emits events |
| Confirmation | Shows/speaks the prompt, captures the answer | Generates the prompt from the structured action, verifies, enforces |
| Safety limits, policy, audit | None | All |
| Focus, presence, notifications | Local indicators only | Phase-4 attention queue is built; control presence and delivery remain proposed (§6.6, §17). |

The built nova MCP tools cover node/inventory/fs (phase 2), `session_*` (phase 3), and `attention_*` (phase 4). Other services and device-facing flows in this table are design proposals, not claims of implementation.

### 3.4 Crates and processes

| Piece | Kind | Notes |
|-------|------|-------|
| `nova-proto` | existing crate | Gains `control` message module, binary frame codec, roles, capabilities (§5). |
| `nova-link` (new, extracted in phase 1) | library crate | Key generation, pairing client state machine, Bound-state store, mTLS dial, reconnect/backoff, hello/minor negotiation. Used by `nova-client` and `nova-control`, so control reuses "exactly the same pairing flow". |
| `nova-core` | existing crate | New modules `control` (gateway), `conversation`, `speech`, `policy`, `notify`, `avatar`, `brain`. |
| `nova-control` (new) | PC application (Tauri, ND28): Rust backend crate + web-technology window | Runs in the user's **interactive desktop session** (microphone and audio devices are not available to Session 0 services; same reasoning as D6). |
| ESP32 firmware | separate project, later | Implements the same protocol; Rust on ESP-IDF (ND23). |

PC app CLI mirrors `nova-client` (§8.2 of phase 1): `nova-control run`, `status`, `fingerprint`, `reset`. State directory is separate from nova-client's (`%LOCALAPPDATA%\nova-control` vs `%LOCALAPPDATA%\nova-client`), with its own keypair, pinned core key, certificate and pairing listener/firewall rule.

## 4. Identity, roles and pairing

### 4.1 Same flow, one extra decision

The user: "la misma logica, en nova-core puedo habilitar que nova-client quiero autorizar". The flow of phase-1 §4.2 is unchanged (keys, announce, pending, review, approve, CSR, signed bundle, bind, hello). Differences:

| Step | Change |
|------|--------|
| Announce | mDNS service is still `_nova-client._tcp`; a new TXT record `app` = `client` or `control` says which program announces. Unpaired controls open the same temporary, LAN-only pairing listener. |
| Review | `nova node list --pending` shows an `app` column. |
| Approve | `nova node approve <id> --role node\|control`. The default is the announced `app`; if `--role` disagrees with `app`, core refuses (prevents a mis-click that would approve a nova-client as a control). |
| Issue | The certificate carries the **role** (§4.3). |
| Store | `nodes.role` in core's database (§14). |
| Same machine | `win-desktop` (role node) and `win-desktop-control` (role control) are two identities, two keypairs, two approvals. |

Control ids match `^[a-z0-9-]+$` (no `/`, never a child path) and are unique across the single `nodes` table, so a control can never collide with a node path.

### 4.2 Roles are disjoint

| Rule | Enforcement point |
|------|-------------------|
| A node cannot issue control commands (`control.*`, audio frames, `confirm.response`, `avatar.*`, `notify.ack`). | Gateway ACL by role, per message kind (§5.5); violation = `error: denied`, audit, connection dropped after repeated violations. |
| A control is never an exec/fs target. | Registry resolver `exec_target(id)` returns only `role = node`; the router has no other path to a connection. |
| `hello` cannot claim a role. | Role comes only from the certificate; `hello.app` is informational and must match. |
| Certificate role must equal the stored role. | Database is authoritative; mismatch rejects the connection. There is no in-place role change: change = revoke, re-pair. |
| A control has no children and sends no `inventory.report`. | `hello.child_nodes` ignored for controls. |

### 4.3 Role in the certificate

The role is a **URI subjectAltName** of the issued client certificate: `urn:nova:role:control` (or `urn:nova:role:node`), next to `urn:nova:id:<node-id>`. Reasons: standard X.509, no private OID registry, easy with `rcgen`. Keys and signatures are **ML-DSA-87** everywhere (CNSA 2.0, phase-1 §5.4, decision D17; this supersedes the earlier ECDSA P-256 choice made for ESP32 compatibility, see OQC7). Lifetime and renewal are unchanged (30 days, renewed over the mTLS channel); revocation is unchanged (`certificates.revoked_at`, checked on every connect). A certificate without a role SAN is treated as role `node` (phase-1 certificates stay valid).

### 4.4 CLI additions (server only, D12)

| Command | Purpose |
|---------|---------|
| `nova node approve <id> [--role node\|control]` | Approve with role (phase 1). |
| `nova node list [--pending] [--role ...]` | Role column and filter (phase 1). |
| `nova control status` | Online surfaces, capabilities, current focus, presence. |
| `nova control focus clear` | Force focus back to the nova agent. |
| `nova control presence set <control-id>` | Operator override of presence. |
| `nova confirm list\|approve\|deny <id>` | Server-side confirmation channel (§8.4). |
| `nova speech list\|set\|test\|health` | Providers (§9). |
| `nova avatar add\|list\|set\|remove\|preview` | Packages (§10). |

## 5. Wire protocol additions

### 5.1 Compatibility policy: tolerant + minor version

**Decision (user): "Tolerante + versión menor".** It supersedes strict unknown-field rejection (commit ff58dfa).

| Rule | Detail |
|------|--------|
| Major | `v` in the envelope stays the **major** version. A different major is rejected (`UnsupportedVersion`), as today. |
| Minor | `hello` carries `protocol_minor` (the sender's highest). `hello_ack` returns `accepted_minor = min(both)`. Both sides then behave as that minor. Phase 1 ships wire **1.0**; control kinds arrive as **1.1**. |
| Additive only within a major | New optional fields, new message types, new enum values, new error codes. Anything else (removing, retyping, changing semantics) needs a major bump. |
| Unknown fields | **Ignored** on every message, in the envelope and in payloads, by every role. |
| Unknown `type` | Decoded as an opaque message. If it carries no `ref` it is answered once with `error: unsupported` (rate limited); if it has a `ref` (it answers something) or is an event it is dropped and counted. Never fatal. |
| Unknown enum values | Mapped to an `unknown` variant (`ErrorCode`, stream kind, WriteMode, FsEntryKind...) and handled conservatively. |
| Sender gating | A peer must not send a kind whose `since` minor exceeds `accepted_minor`; receivers must still tolerate it. |
| `crit` | Optional envelope field `crit: ["field", ...]`: names of payload fields the receiver **must understand**, else it answers `error: unsupported` and does nothing. Used when a field narrows or restricts behavior and was added after minor 0 (the JWS technique). |
| Size limits | `max_envelope_bytes` (default 1 MiB, ESP32 may declare less), JSON nesting limit 64, binary frame limit from `max_frame_bytes`. Oversize → `error: invalid` and drop. |

**Safety limits must be validated explicitly, not by unknown-field rejection.** Under strict parsing a typo such as `timeout_sec` failed loudly; under tolerant parsing it silently disappears. Therefore:

| Limit | Rule |
|-------|------|
| `exec.request.timeout_secs`, `max_output_bytes` | Absent or `null` means **the node's default**, never unlimited; `0` is `invalid`. |
| Ceilings | Every node enforces its own local maximum timeout and output cap regardless of what core asks; the request is clamped and the result reports `truncated`/`timeout`. |
| Core side | Requests are built from typed structs, so a typo cannot compile; a newer restriction field uses `crit`. |
| Tests | A positive-control test per limit: a request with a misspelled limit key gets the default and ceiling, not "unlimited". |
| Stream, audio, confirmation limits | Declared in `hello_ack` (`limits`) and enforced by core independently of what the surface sends (§5.2). |

### 5.2 Binary stream frames

Audio does not use base64 and does not use JSON. WebSocket **binary** messages carry frames; WebSocket **text** messages carry JSON envelopes as before. Binary frames exist only on WebSocket connections; Unix-socket and stdio transports (newline JSON) carry none, which matches that only controls use them.

```
 0        1        2                6                10
 +--------+--------+----------------+----------------+----------------...
 | kind   | flags  | stream_id u32  | seq u32        | payload
 +--------+--------+----------------+----------------+----------------...
 (big endian, header 10 bytes, total <= max_frame_bytes)
```

| Field | Meaning |
|-------|---------|
| `kind` | `0x01` audio, `0x02` blob (avatar package data). Unknown kinds are dropped. |
| `flags` | bit0 `LAST` (final frame of the stream); other bits reserved, ignored. |
| `stream_id` | Allocated **by core only**, per connection, monotonically increasing, never reused. Announced in a JSON message (`control.listen.accept`, `control.speak.start`, `avatar.fetch` reply), which also fixes direction, codec and limits. |
| `seq` | Per stream, from 0. TCP keeps order; `seq` detects drops and aids debugging. Audio tolerates gaps (concealment). |
| payload | One codec frame (Opus packet or PCM16 chunk, 20 ms by default) or a blob chunk. |

| Rule | Value |
|------|-------|
| Frames for an unknown/closed stream id | Dropped silently, counted; > 100 in a row closes the connection. |
| Frame before the opening JSON was acknowledged | Not allowed; the device buffers locally (≤ 1 s) until `listen.accept`. |
| Max concurrent streams per control | 1 up + 1 down audio, 1 blob. |
| Max uplink utterance | 30 s default (`limits.max_listen_secs`), then core ends the stream. |
| Max frame | `max_frame_bytes`, default 4096, device may declare less (e.g. 1500). |
| Downlink pacing | Core sends TTS at most ~2× realtime so a small device buffer cannot overflow. |
| A dropped connection ends every stream | No resume; the partial utterance is discarded, never executed (§13). |

Existing `exec.stream` and `fs.*` keep base64 in JSON in this phase (changing them is a later additive minor, not needed now).

### 5.3 Capabilities and `hello`

`hello` is extended (all additions optional, so phase-1 nodes remain valid):

```json
{
  "type": "hello",
  "payload": {
    "node_id": "win-desktop-control", "client_version": "0.1.0",
    "protocol_version": 1, "protocol_minor": 1,
    "os": "windows", "app": "control", "child_nodes": [],
    "capabilities": {
      "audio_in":  {"codecs": ["opus", "pcm16"], "sample_rates": [16000], "channels": 1, "frame_ms": [20]},
      "audio_out": {"codecs": ["opus", "pcm16"], "sample_rates": [24000, 16000], "channels": 1},
      "text_in": true, "text_out": true,
      "screen": {"width": 480, "height": 320, "color": "rgba8", "fps_max": 30},
      "leds": null, "button": false,
      "wake_word": {"local": true, "phrases": ["oye nova"], "model": "nova-es-en-v1"},
      "follow_up": true,
      "avatar": {"formats": ["nvav1-rgba8", "png-sheet"], "storage_bytes": 33554432, "installed": [{"id": "nova.default", "version": "1", "variant": "m", "sha256": "..."}]},
      "limits": {"max_envelope_bytes": 1048576, "max_frame_bytes": 4096},
      "language": "es-ES"
    }
  }
}
```

`hello_ack` adds: `accepted_minor`, `features` (core features the peer may use), `limits` (listen seconds, follow-up window, confirmation timeout, rate limits), and, for controls, the assigned avatar offer (§10.5). Capabilities describe I/O only and **never grant authority**; authority is the certificate role (§4).

| Capability absent | Core behavior |
|-------------------|---------------|
| `audio_in: null` | Surface is text-only for input; no listen/wake flows. |
| `audio_out: null` | Replies and notifications are text/LED only; confirmation cannot be spoken, must be on screen/button/CLI. |
| `screen: null` | No text display; replies shorter, spoken; avatar mapped to LEDs or nothing. |
| `leds: null` and `screen: null` | Valid if `audio_out` exists (pure speaker/mic). |
| `audio_out`, `screen`, `leds` all null | **Rejected** at hello (`error: invalid`): a surface must have at least one way to answer. |
| `wake_word: null` | Surface triggers listening by button or text only. |
| `button: false` and no `screen` | Confirmation by voice only (§8.3). |
| `follow_up: false` | No wake-word-less listening windows, except a confirmation window. |
| `avatar: null` | No avatar events are sent. |

`control.capabilities.update` lets a surface change them while connected (headphones plugged, mic muted, screen blanked); core re-evaluates routing, not authority.

### 5.4 Control message kinds (minor 1.1)

Direction: C = control → core, K = core → control. All use the phase-1 envelope; `node` is the control id.

| Type | Dir | Payload (key fields) |
|------|-----|----------------------|
| `control.capabilities.update` | C | changed capability subset |
| `control.listen.start` | C | Audio format, optional `max_ms` and `wake`; see below. |
| `control.wake` | C | `phrase`, `confidence`, `ts_ms`, `model`; sent on local detection; carries no audio |
| `control.listen.accept` | K | `ref` = wake id, `stream_id`, `codec`, `sample_rate`, `max_secs`, `follow_up_secs` |
| `control.listen.reject` | K | `reason`: `busy`, `other_surface`, `stt_unavailable`, `rate_limited`, `muted`, `unauthorized` |
| `control.listen.end` | K | `stream_id`; core ended endpointing, stop sending (the surface may also end with `LAST`) |
| `control.listen.cancel` | C | user/button aborted, discard |
| `control.transcript` | K | `utterance_id`, `text`, `final` bool, `provider`; for display ("you said") |
| `control.text.input` | C | `utterance_id` (client ULID, used to deduplicate), `text` |
| `control.text.reply` | K | `utterance_id`, `delta` or `text`, `final`, `speakable` bool; chunked to fit `max_envelope_bytes` |
| `control.speak.start` | K | `utterance_id`, `stream_id`, `codec`, `sample_rate`, `text` (for captions) |
| `control.speak.end` | K | `stream_id` (the audio stream also ends with `LAST`) |
| `control.speak.cancel` | C, K | barge-in or button (C); core aborts a reply (K) |
| `control.speak.done` | C | playback finished; drives follow-up window and notification queueing |
| `control.focus.state` | K | `target`: `agent` or `{node, session_id, title}`, `since`; broadcast to all controls on change |
| `control.focus.leave` | C | explicit leave (button/UI), equivalent to the leave phrase |
| `control.presence.claim` | C | explicit "I am here" (button/UI), equivalent to the phrase |
| `control.presence.state` | K | `here` bool, `reason` (`last_spoke`, `explicit`, `other`, `stale`) |
| `control.mute` | C | `on` bool; core stops expecting wake events |
| `notify.event` | K | `notification_id`, `kind` (`agent_finished`, `agent_failed`, `agent_needs_input`, `info`), `title`, `text`, `urgency`, `mode`: `speak` or `silent`, `session` ref |
| `notify.ack` | C | `notification_id`, `how`: `heard`, `seen`, `dismissed` |
| `confirm.request` | K | `confirm_id`, `digest`, `tier`, `spoken_text`, `display_text`, `expires_ms`, `accept`: `["voice","button","screen"]`, optional `challenge` (§8.3) |
| `confirm.response` | C | `confirm_id`, `digest`, `decision` (`approve`/`deny`), `method` |
| `avatar.state` | K | `state`, `expression`, `seq`, `ttl_ms` (§10.4) |
| `avatar.motion` | K | `motion`, `loop` |
| `avatar.offer` | K | `package`, `version`, `variant`, `format`, `size`, `sha256` |
| `avatar.fetch` | C | `package`, `version`, `variant`; core replies with `stream_id` and blob frames |
| `avatar.have` | C | installed packages after a fetch (also in capabilities) |
| `error` (phase 1) | both | new codes, additive: `unsupported`, `busy`, `rate_limited`, `limit`, `unauthorized` |

`heartbeat` and the offline rule (3 missed) are unchanged.

### 5.5 Role ACL per message kind

| Kinds | node | control |
|-------|------|---------|
| `hello`, `hello_ack`, `heartbeat`, `error` | yes | yes |
| `inventory.report`, `exec.*`, `fs.*` (replies) | yes | **denied** |
| `control.*`, `notify.*`, `confirm.*`, `avatar.*`, binary frames | **denied** | yes |
| Pairing messages | only while Unpaired | only while Unpaired |

Enforced at the gateway before parsing the payload, with the role taken from the verified certificate, not from the message.

## 6. Conversation model (core)

For `control.listen.start`, `wake` is omitted when false and is set only for detector starts
when the negotiated minor is at least 16. Core transcribes in Spanish and strips a confirmed
phrase, or cancels without forwarding the transcript. If a wake listen reaches its limit, core
sends `listen.end` with `limit` first, followed by `cancelled` if the phrase is not confirmed.

### 6.1 Wake, listen, arbitration

1. The surface detects the wake word locally and sends `control.wake` (no audio). It keeps a local ring buffer (≈ 0.5 s) that never leaves the device; streaming starts after the wake phrase ends.
2. Core arbitrates: it accepts the first wake in a 500 ms window (ties broken by `confidence`), replies `control.listen.accept` with the stream id, and sends `control.listen.reject{other_surface}` to the others. This resolves the case of two surfaces in one room hearing the same phrase.
3. The surface buffers locally (≤ 1 s) until accept, then streams. Avatar goes to `listening` locally at wake time (no round trip needed).
4. Core endpoints the utterance (VAD in core or the provider) and sends `control.listen.end`; the surface also stops at `LAST` or `max_secs`.
5. **Follow-up window.** After a reply finishes (`control.speak.done`), a surface with `follow_up: true` reopens listening for `follow_up_secs` (default ~8 s, ND24) without a wake word. The avatar shows `listening` for the whole window (visible cue, audible cue optional); the window is an explicit, bounded, user-configurable exception to NG2. A confirmation window works the same way (§8.3).
6. The wake phrase itself is not in the transcript; `control.wake.phrase` is metadata only.

### 6.2 Utterance pipeline

STT final text (or `control.text.input`) goes through a **deterministic router in core before any LLM** sees it:

| Order | Intercept | Matching | Effect |
|-------|-----------|----------|--------|
| 1 | Pending confirmation | Phrase set for yes/no (+ challenge) | Resolves §8, never reaches the LLM |
| 2 | Cancel | "nova, para", "nova, cancela" (configurable) | Aborts current brain turn / speech |
| 3 | Presence | "oye nova, ahora estoy aquí" | Moves presence to the speaking surface, acknowledges there |
| 4 | Leave | "nova, salí", "nova, volvé" (§6.4), when focused | Returns focus to the nova agent |
| 5 | Aside | "nova, aparte, ..." when focused | One-shot to the nova agent, focus unchanged |
| 6 | Default | everything else | To the current focus target |

Phrase sets live in core settings, are normalized (case, accents, punctuation) and fuzzy-matched on the whole utterance start, in Spanish and English. They are the only text that the router interprets itself; everything else is for the brain. The defaults are exactly the phrases the user gave (ND29); more can be added in settings. A command phrase is only heard inside an open listening window (after a wake phrase, or in the follow-up window while focused, §6.1); the router accepts it with or without the leading "nova," and with or without a wake prefix ("oye nova, para"). Bare "nova" is not a wake phrase (§11.4).

### 6.3 The brain: nova agent

The built brain is the self-hosted **full Gentle Shell** in RPC mode inside nova-core, started with `nova-core brain`. Its nova MCP tools cover node/inventory/fs, `session_*` and `attention_*`; see [phase 2](../../odd/tasks/phase-2.md), [phase 3](../../odd/tasks/phase-3.md) and [phase 4](../../odd/tasks/phase-4.md). Only `gentle-shell-server` sessions are controlled. The table below retains earlier proposals where not superseded; it does not assert those control-specific tools or policy services exist.

| Aspect | Design |
|--------|--------|
| What | Full Gentle Shell self-hosted in nova-core, in RPC mode (`nova-core brain`). The earlier host-user and reattachment details are proposals, not the definition of the built brain. |
| How core talks to it | Gentle Shell RPC streams assistant text and tool events; the control-facing conversation layer remains to be built. |
| Tools | Built nova MCP tools: node/inventory/fs, `session_*`, `attention_*`. The earlier proposed `focus_set`, `notify`, `avatar_express`, speech/avatar configuration tools and policy engine remain proposals. |
| Turn context | Core prepends structured metadata to each turn: surface id, capabilities (voice or text, screen), current focus, pending notifications. |
| Style | The agent prompt (a core-owned file) asks for short, speakable replies; long output goes to text-capable surfaces. |
| Concurrency | One turn at a time; a new utterance during a turn is queued unless it is a cancel (intercept 2). |
| Context growth | Pi's own compaction applies; no custom memory in this design. |

The earlier phase-3 session-creation uncertainty is **superseded**: the session bridge is built in [phase 3](../../odd/tasks/phase-3.md). Permission confirmation on a control surface remains a future design question.

### 6.4 Focus and leaving

| Aspect | Design |
|--------|--------|
| Default | The user talks to the **nova agent**. |
| Attach | The user says, for example, "oye nova, manda a gentle-shell en linux-1 abrir el proyecto xxx y vamos a hablar sobre como vamos a hacer esta feature". The brain resolves node and project, calls `session_open`, then `focus_set(session)` with the initial prompt. Core persists focus. |
| While focused | Default route (intercept 6) is the remote session: the transcript is sent via the bridge as a user message; the session's assistant output returns through the voice renderer (§6.7). |
| Belongs to the user | One `focus` row per user. Any surface's utterance goes to the same target; any surface can leave. All controls receive `control.focus.state` and show it (avatar tint, title bar, LED color). |
| Leave | Deterministic phrases, intercept 4: "nova, salí", "nova, volvé" (ND29); or `control.focus.leave` (button/UI), or `nova control focus clear`. The set is configurable. Leaving **detaches** only; the remote session keeps running (the `rpc` detach semantics). Core replies "vale, vuelvo a hablar contigo". |
| Aside | "nova, aparte, ¿qué hora es?" asks the nova agent once without leaving. |
| Automatic leave | Remote session ended, node offline for more than 60 s, or the session was closed elsewhere: focus returns to the nova agent with a spoken/visual notice. |
| Re-attach | Free-form, handled by the brain (not a router phrase): "oye nova, vuelve a la sesión de linux-1" → `focus_set` on a tracked session. |

### 6.5 Presence and where replies go

The user's idea: "seguramente lo hara en el ultimo desde el que hable, pero.. si cambio de habitacion y le digo 'oye nova, ahora estoy aqui' deberia de identificar que he cambiado de lugar y contestar en el."

| Rule | Detail |
|------|--------|
| Presence | One `presence` row per user: the control id where the user is. |
| Implicit | A successful wake/utterance or text submit on a surface sets presence to it (`last_spoke`). |
| Explicit | "oye nova, ahora estoy aquí" (intercept 3) or `control.presence.claim` sets presence to the speaking surface and answers there ("vale, aquí"). Useful when the user moves without having anything to ask, so pending notifications follow them. |
| Replies | Always go to the surface that originated the utterance. |
| Notifications | Spoken (mode `speak`) on the presence surface, in the **short form** ("terminó la tarea en linux-1", ND30); the detail is given only on request ("dime más"), see §6.6. |
| Other surfaces | Receive the same notification as **silent** (mode `silent`): toast/text and a `notify` avatar motion on screens, a single soft LED pulse on screenless devices, **no sound**. Justification: speaking in several rooms wakes people and repeats itself; but dropping it entirely would lose information if the user left the presence room. Per-surface setting `mirror: silent\|off`, default `silent` on screens, `off` on LED-only devices. |
| Presence surface offline | Core does not speak elsewhere by default; the notification is queued and shown silent on others; setting `fallback_speak` (default off) allows speaking on the most recently active other surface. |
| Stale presence | After `presence_ttl` (default 4 h) without any user activity, notifications are silent + queued; at the next wake the nova agent says "tienes 1 aviso pendiente". |
| Do not talk over the user | If the user is speaking, the reply stream is playing or a confirmation is pending, the notification waits in a queue (urgency `high` may interrupt after the current sentence). No quiet hours by default (ND31); configurable in settings. |
| Delivery tracking | `notify.ack`; unacked notifications are re-shown silently and re-offered at the next wake. Expire after 24 h. |

### 6.6 Notifications: "agent finished"

The built phase-4 attention queue supersedes the earlier proposed `notify.event` notification service for agent-finished / needs-input handling. Its events are `needs_you`, `failed`, `finished`, `notice`, and `cleared`; the operator op is `attention`, with the indicator `⚑ N pendientes`. The brain's focus rule is **never interrupt; attend on request, then return**. See [phase 4](../../odd/tasks/phase-4.md) for the queue and [phase 3](../../odd/tasks/phase-3.md) for the session bridge. Control-facing attention push and the Windows view are still to be built (§17); spoken notices and confirmations remain future proposals.

#### Session-list lineage assumption

The inspected gentle-shell-server source builds its list from `State.sessions`
(`crates/server/src/host.rs:1057`). Entries are registered by opening or
restoring a server session, or launching a bot assignment (`host.rs:1199`,
`:3060`, `:3204`, `:3338`); subagent events update their owning session's
background task set instead (`host.rs:795`, `:3561`). The wire session entry
has no parent, role, or origin field (`crates/pi-rpc/src/remote/relay.rs:2570`).
Nova therefore assumes listed sessions are primary, not Gentle Agents subagents;
this is an assumption about the inspected server implementation, not a wire
protocol guarantee. A read-only live list of node `linux-1` returned one
working primary session; this single snapshot cannot prove all future cases.
The server's `Session` struct has no lineage field (`host.rs:539-597`); its
`background` set (`:567`) and `note_background` (`:796-820`) track subagents
under their parent, while `SessionInfo` is built at `:1057-1070` without
lineage. Nova treats listed sessions as orchestrators when lineage is absent.
If upstream adds an optional camelCase `parentId` to list entries, the client
excludes entries with a parent from attention monitoring; absent or null keeps
the current behavior. A reliable lineage signal remains an upstream dependency.

#### Current attention list fields

`control.attention.list` returns `control.attention.list.result` with `items` and
`counts`. Each item may include `detail` (the question text), `question_id`, and
`options` (an ordered array of strings); these fields can be absent when the
node has not supplied them. For `finished` and `failed` items, the client first
debounces the terminal transition, then emits the session title followed by
`terminó` or `falló`, respectively. A bounded session read can enrich `detail`
with the latest assistant report, truncated to about 400 characters; a late
result is discarded if the session changed state. If the watcher disconnects
while a terminal transition is pending, reconnect backoff starts immediately;
the last observed terminal state is committed at its debounce deadline during
backoff, and an unchanged failed baseline is not emitted twice. For deterministic
testing, `NOVA_ATTENTION_DEBOUNCE_MS` can shorten the two-second debounce (values
above 2000 are capped at 2000). A full outbound queue retries terminal delivery
asynchronously; a closed queue logs a delivery failure. `control.attention.changed` reports count changes, may include an item, and
may carry `resolved_ids`, an array identifying items that left the pending set.
Clients should reconcile with `control.attention.list` after reconnecting or
losing events. Clients must not assume that a missing question or options
means the session has no pending question.

A node's enriched `attention.event` uses `update_only: true` and names
`update_only` in the envelope's `crit` list. Core updates a matching open
`needs_you`, `finished` or `failed` item for the same node, session and `since`.
For `needs_you`, enrichment can recover a lost initial event unless a resolved
item exists for the same node, session and `since`. Finished and failed
enrichment only updates an existing open item. Older cores that do not understand the
critical field refuse enrichment rather than recreating a withdrawn item.
Ordinary attention events omit the field.

`control.attention.answer` accepts `attention_id` and `value` (selected option
or free text). Core re-reads the owning session before routing the answer and
returns `control.attention.answer.result` with `ok` only on confirmed success.
An unconfirmed answer is rejected and remains pending. A non-pending item is
rejected with `error: invalid`. Core uses the additive node messages
`session.answer.verified` and `session.answer.verified.result` (minor 10);
older nodes are refused rather than treated as having confirmed an answer.
The existing `control.session.answer` and `session.answer` semantics are unchanged.

The Windows main window and desktop widget show pending attention in a separate
badge and dismissible modal; finished and failed entries are informational and use
`control.attention.resolve` with dismiss, while answers use `control.attention.answer` and do not
become conversation turns. The widget badge opens the modal rather than the
conversation bubble. Both surfaces reconcile after reconnect and event loss and
remove `resolved_ids` as they arrive. The legacy brain-generated attention chat
push is sent only to controls negotiated below minor 10; unrelated proactive
chat delivery is unchanged. When only modern controls are online, the legacy
announcer retires its chat delivery work without resolving the attention item;
it does not invoke its brain-generated chat speaker. That speaker only creates
chat text, not audio. In the notification voice flow, `siguiente`/`next`
skips any item without resolving it; `vale`, `visto`, `ok`, `okay`, `entendido`
or `de acuerdo` marks an informational finished or failed item as seen.

### 6.7 Voice rendering of remote output

Remote agent output is long and full of code. Core's voice renderer, before TTS: strips markdown and code blocks, drops tool-call noise, speaks at most N sentences (default 3), and tells the user "el resto está en pantalla / dime 'sigue'" when truncated. The full text always goes in `control.text.reply` for surfaces with a screen. Summaries of long remote output are written by the nova agent with the model (ND27); the stripping and sentence cap above remain as the pre-pass and as the fallback when the brain is unavailable.

## 7. Full flow: "oye nova, manda a gentle-shell en linux-1..."

```mermaid
sequenceDiagram
    autonumber
    participant U as User
    participant P as PC control (win-desktop-control)
    participant K as nova-core
    participant S as Speech provider
    participant B as nova agent (Pi on core)
    participant N as nova-client linux-1
    participant R as gentle-shell session (linux-1)
    participant E as ESP32 control (kitchen)

    U->>P: "oye nova" (local wake word)
    P->>K: control.wake (no audio)
    K-->>P: control.listen.accept (stream 7)
    P->>K: binary audio frames, stream 7
    P->>P: avatar: listening
    K->>S: stream audio to STT
    S-->>K: transcript "manda a gentle-shell en linux-1 abrir el proyecto xxx y vamos a hablar..."
    K-->>P: control.transcript (final), listen.end, avatar.state thinking
    K->>K: router: no intercept, focus = agent
    K->>B: user message + turn metadata
    B->>K: MCP inventory / fs find "xxx" on linux-1
    K->>N: fs.list / exec (policy: read-only, no confirmation)
    N-->>K: results
    B->>K: MCP session_open(linux-1, /path/xxx, "hablemos de la feature")
    K->>N: create session (OQ1 mechanism), attach rpc
    N->>R: open project, send initial prompt
    B->>K: focus_set(session linux-1/xxx)
    K-->>P: control.focus.state (session)
    B-->>K: "Abierto xxx en linux-1, estás conectado a esa sesión"
    K->>S: TTS (sentence by sentence)
    K-->>P: control.speak.start (stream 8) + binary audio + avatar speaking
    P->>U: speaks reply, avatar happy
    Note over U,R: Conversation continues: follow-up window, utterances go to the remote session via the bridge
    U->>P: "(follow-up) ¿qué opciones hay?"
    P->>K: audio -> STT -> router -> bridge
    K->>R: user message over rpc
    R-->>K: streamed answer
    K->>K: voice renderer (strip code, truncate)
    K-->>P: text reply (full) + spoken reply
    U->>P: "nova, salí"
    K->>K: router intercept: leave, detach rpc (session keeps running)
    K-->>P: control.focus.state (agent), "vale, vuelvo a hablar contigo"
    Note over R,K: later, the user is on another surface
    U->>E: "oye nova, ahora estoy aquí" (ESP32 in kitchen)
    E->>K: wake -> audio -> transcript
    K->>K: router intercept: presence = kitchen
    K-->>E: control.presence.state here, "vale, aquí"
    R-->>K: agent finished (rpc event, tracked session)
    K->>K: notification service: presence = kitchen
    K-->>E: notify.event mode speak + TTS "terminó la tarea en linux-1"
    K-->>P: notify.event mode silent (toast, no sound)
    E->>K: notify.ack heard
```

## 8. Safety: confirmation of destructive actions

User decision: "Confirmar acciones destructivas". Phase-1 D5 (unlimited control) still holds for the operator CLI. Voice and text are different: transcription errors, ambient audio and false wakes can produce commands the user never meant. The confirmation layer therefore applies to actions originating from a control conversation, and is **enforced in the policy engine of core at the tool boundary**, not by the LLM prompt.

### 8.1 What is destructive

| Tier | Examples | Behavior |
|------|----------|----------|
| 0 read-only | `fs.list`, `fs.read`, inventory, `session_list`, read-only commands on the allowlist (`ls`, `cat`, `git status/log/diff`, `df`, `ps`, `uptime`, ...) | Runs without confirmation. |
| 1 mutating, recoverable | `fs.mkdir`, creating a new file, opening a gentle-shell session, focus changes, speech/avatar configuration | No confirmation (the user asked for it by name); audited. |
| 2 destructive | Overwrite/truncate/append of an existing file, delete, moving over existing data, `rm`, `dd`, `mkfs`, `git reset --hard`, `git clean`, `git push --force`, branch/DB drops, kill/stop services, shutdown/reboot, package removal, `chmod/chown -R`, `curl \| sh`, installing software or downloading models (§9.3), `nova node revoke/remove`, closing/killing a gentle-shell session | **Confirmation required.** |
| 3 critical | Tier 2 on many targets or recursive on a parent directory, revoking/removing a node or control, wiping data, changing CA/pairing, disabling the policy | Confirmation with challenge (§8.3), restricted channels per policy. |
| unknown | Free-form shell commands not on the read-only allowlist and not recognized | Treated as tier 2 (a heuristic cannot soundly prove an arbitrary command safe). |

The command classifier is a best-effort pattern/AST matcher; its safe direction is "confirm". A user-extendable `trusted_commands` list (settings, editable by `nova` CLI only, never by voice) removes confirmation for commands the user finds annoying. The default strictness is decided (ND25): every voice-originated shell command that is not read-only (allowlist) or on the trusted list is confirmed. Actions inside a remote gentle-shell session are governed by that session's own permission model; its permission questions are relayed as confirmations (§8.5), they are not classified by core.

### 8.2 Mechanism

1. The brain calls an MCP tool. The policy engine receives the **structured action** (tool, node, args) plus conversation context (control id, utterance id).
2. If tier ≥ 2, the action is **suspended**; core stores a `confirmations` row with the action and its `digest` (SHA-256 over the canonical action), state `pending`, `expires_at` (default 30 s).
3. Core generates the prompt **from the structured action**, not from LLM text: "Voy a borrar /home/linux-1/xxx/build en linux-1 (recursivo). ¿Confirmas?". The LLM cannot rephrase it, so it cannot make a dangerous action sound harmless (prompt-injection defense, §12).
4. `confirm.request` goes to the presence surface (and silently to the others, who cannot answer unless they have a button/screen; see §8.3).
5. The answer arrives as `confirm.response{confirm_id, digest, decision}` (from a button/screen) or as a transcript matched by intercept 1. Core compares the digest, checks expiry, checks the answering surface is allowed, then resumes or discards the action. Single use.
6. **Deny by default**: timeout, wrong digest, another pending request, disconnect, or core restart cancel the confirmation. The tool call returns `denied: not_confirmed` to the brain, which says so.
7. Every request and decision is audited with control id, method, utterance digest, and the action.

### 8.3 Channels and the screenless ESP32

| Surface capability | How the user confirms |
|--------------------|-----------------------|
| Speaker + mic (any) | Core speaks the prompt, the surface opens a confirmation window without wake word (6 s), the user says "sí, confirmo" / "no". Matching is deterministic and strict: bare "sí" is accepted for tier 2 only if the prompt repeated the target; "ok", "vale" and silence are not approval. |
| Tier 3 (challenge) | The prompt includes a short random challenge: "di 'confirmo siete cuatro'". Defends against TV/ambient audio and mis-transcription. |
| Screen | Prompt text plus Confirm/Cancel buttons; also voice. |
| Physical button (`button: true`) | Short press = approve, long press = deny; LED amber pulse while pending. |
| Screenless, no button | Voice only (with the challenge for tier 3). Spoken prompt + LED amber pulse; if `audio_out` is also missing the action is denied (cannot be confirmed). |
| Server CLI | `nova confirm approve <id>` on the homelab (D12 channel); can be mandated for tier 3 by policy. |

Policy `confirm_channels` per control (settings): which methods count for each tier. Default: tier 2 any, tier 3 `challenge-voice` or `screen`/`button`/CLI.

### 8.4 Cross-cutting rules

| Rule | Reason |
|------|--------|
| Confirmation answers are accepted only from the surface that issued the original utterance or the presence surface, and only for the digest shown. | A different pending request cannot be approved by accident. |
| A control with `trust: restricted` (settings) cannot confirm tier 3 at all. | A less trusted ESP32 in a shared room. |
| Only one confirmation pending per user; the second queues. | No ambiguity about "sí". |
| Confirmation is not a defense against a compromised control (it answers its own prompt); that is covered by revocation and by tier-3 channel restrictions (§12). | Honest scope. |

### 8.5 Confirmations from remote sessions

If a gentle-shell session asks the user for permission (Pi RPC UI request), core converts it to `confirm.request` with `tier: relayed`, shows the session's text, and forwards the answer. Its digest binds to the remote request id. This depends on the Pi RPC UI protocol (OQC3).

## 9. Speech providers

### 9.1 Abstraction

Core's `speech` module defines two traits; providers are plugins configured by data, not code branches in the pipeline.

| Trait | Contract |
|-------|----------|
| `SttProvider` | `open(lang, hints) -> session`: push PCM16 16 kHz frames; receive events `partial(text)`, `final(text, language, confidence)`, `error`; `health()`. |
| `TtsProvider` | `synthesize(text, voice, lang) -> stream of PCM16 chunks (+ sample rate)`; `voices()`; `health()`; cancellable. |

| Provider kind | Notes |
|---------------|-------|
| `process` | Core supervises a local process (e.g. whisper.cpp / faster-whisper server, Piper) via a node-local exec; started lazily. |
| `wyoming` | Wyoming protocol (Whisper/Piper servers as used by Home Assistant); a natural fit on a homelab. |
| `http` | OpenAI-compatible `/v1/audio/transcriptions` and `/v1/audio/speech`, or a configured vendor; credentials by reference (env var or 0600 file), never stored in SQLite or logs. |
| `plugin` | Out-of-process WebSocket provider with a documented JSON/binary contract (reuses §5.2 frames); adding a vendor needs no core change. |

### 9.2 Configuration and fallback

`speech.toml` in core's config directory (schema-validated, edits audited):

```toml
[stt]
primary  = "whisper-local"
fallback = ""          # optional; empty = none
[tts]
primary  = "piper-es"
fallback = ""
[providers.whisper-local]
kind = "wyoming"; endpoint = "tcp://127.0.0.1:10300"; engine = "faster-whisper"; model = "small"; compute_type = "int8"; language = "es"; external = false
[providers.piper-es]
kind = "process"; command = ["piper", "--model", "es_ES-..."]; voice = "es_ES-..."; external = false
```

| Rule | Detail |
|------|--------|
| Local or configured | The user's choice: any provider, local or external. |
| Fallback is optional | If set, used when the primary fails health check, errors, or exceeds the latency budget; if empty, failure is surfaced (§13). |
| External providers | `external = true` means audio/text leaves the LAN. A fallback marked external requires `allow_external_fallback = true`; the provider used is recorded per utterance (audit) so the user can see when audio left the house. |
| Cost/limits | Optional per-provider monthly budget and rate limit for paid APIs. |
| Language | `language` per provider, default `es` (voice language es-ES, ND26); the surface's `language` is a hint. |
| Health | Core probes providers periodically; wake handling consults the cached health (§13). |

### 9.3 The agent can install and configure a provider

"incluso el propio sistema puede montarlo y configurarlo si asi se le pide". The nova agent does it with ordinary tools: `exec`/`fs` on core's local node to install the engine and download a model, then the narrow MCP tools `speech_provider_configure` (writes only validated entries to `speech.toml`) and `speech_provider_test` (synthesize a sample, transcribe it back, report latency). Safeguards: installing software and downloading models is **tier 2** (confirmation, with the plan shown); a provider is activated only after `speech_provider_test` passes; the previous config is kept for rollback; changes are audited. Sizing for the homelab is in §9.5.

### 9.4 Streaming and latency

TTS is produced sentence by sentence from the brain's streamed text so playback starts before the full answer exists. Targets (LAN, local providers; to be measured; the end-of-speech target assumes faster hardware than the CPU-only homelab, see §9.5): wake → `listen.accept` < 150 ms; end of speech → first audio < 1.5 s for short answers; barge-in (wake during speech) cancels playback within 200 ms (`control.speak.cancel`).

### 9.5 Sizing: the homelab (CPU only)

The homelab is an Intel i5-8500 (6 cores, no SMT) with 16 GB RAM and **no GPU** (ND26). First provider, local on CPU: **faster-whisper** (int8, `small` or `base`, via Wyoming) for STT and **Piper** with an es-ES voice for TTS. All numbers below are estimates to be measured in the step-C spike (§15), not promises.

| Aspect | Expectation |
|--------|-------------|
| Memory | `small` int8 ≈ 1 GB RAM, `base` less, Piper tens to a few hundred MB: fits in 16 GB next to core and the nova agent. |
| Short commands (2-5 s of speech) | STT roughly 1-3 s with `small` int8, about half that with `base`; Piper synthesizes faster than real time, first sentence well under 1 s. End of speech → first audio ≈ 2-4 s including the brain turn, i.e. slower than the §9.4 target. |
| Long dictation | Slow on CPU: a long utterance (up to the 30 s listen limit) can take about as long as the speech itself to transcribe with `small`. Streaming partials and `base` mitigate it; accuracy drops with `base`. |
| CPU contention | STT competes with core, SQLite, the nova agent process and any local build for the same six cores; STT concurrency is capped at 1. |
| External provider | **Optional and configurable, not mandatory** (§9.2): a faster external or GPU-backed provider can be added as primary or fallback, flagged `external`, with explicit consent; nothing requires it. |

## 10. Avatar

User: "que haya algo generico, como una carita en pixels, pero que sea totalmente configurable... expresiones, animaciones cuando haya movimiento, etc.. y sera comun para todos los control".

### 10.1 Principle

Core owns **meaning** (state, expression, motion); the surface owns **pixels**. Core never sends images in the event stream. Rendering is local, from an **avatar package** installed on the surface.

### 10.2 States, expressions, motions

| Kind | Values (v1 vocabulary) | Who sets |
|------|------------------------|----------|
| State | `idle`, `listening`, `thinking`, `speaking`, `confirm`, `notify`, `error`, `sleeping`; local-only: `connecting`, `offline` | Core from the pipeline; local states by the surface itself |
| Expression | `neutral`, `happy`, `sad`, `surprised`, `confused`, `alert`, `sleepy` | Pipeline defaults (e.g. `error` → `sad`), and the brain through `avatar_express(expression, ttl)` |
| Motion | `blink`, `nod`, `shake`, `wiggle`, `look_left`, `look_right` | Core events, plus local idle micro-motions (blink every 3-6 s) |

State and expression are orthogonal: `speaking + happy`. Lip movement during `speaking` is driven **locally** from the amplitude of the audio being played; no wire traffic. The vocabulary is open: unknown states/expressions fall back (below), so new ones are additive minors.

### 10.3 Package format (`.novaavatar`)

A package is an archive (zip) of **data only**, never code. Core validates and bakes it; surfaces never parse the archive.

```
my-avatar.novaavatar
  avatar.json            manifest
  frames/<name>.png      source art (PNG, indexed or RGBA)
  preview.png            optional
  LICENSE                optional
```

Manifest (`avatar.json`), design level:

| Field | Meaning |
|-------|---------|
| `format` | Manifest version, integer (`1`); tolerant parsing, unknown fields ignored |
| `id`, `name`, `version`, `author`, `license` | Identity (`id` reverse-DNS, e.g. `nova.default`) |
| `kind` | `"sprite"` (frame sequences; v1). Reserved: `"layered"`, `"vector"` |
| `pixel_art` | bool; scaling must be integer nearest-neighbor |
| `canvas` | Logical width×height of the source frames (e.g. 32×32) |
| `palette` | Optional palette for indexed art (≤ 256 entries) |
| `variants` | Optional authored resolutions: `[{id, width, height, color: "mono1"\|"idx4"\|"idx8"\|"rgb565"\|"rgba8", frames_dir}]`. Missing variants are derived by core |
| `animations` | Map name → `{frames: [{image, ms}], loop: bool\|count, next?, anchor?: {x,y}}`; frame timing in milliseconds, minimum 33 ms (≈ 30 fps cap), default pixel-art pace 125 ms |
| `states` | Map state → `{animation, expressions: {expression: animation}}`; lookup order: `states[s].expressions[e]` → `states[s].animation` → `states.idle.animation` |
| `expressions` | Optional one-frame overlays for `layered` kind |
| `motions` | Map motion → animation name; played once, then returns to the state's loop |
| `idle_motions` | Local random micro-motions `[{motion, min_s, max_s}]` |

Conformance minimum: animations for `idle`, `listening`, `thinking`, `speaking`, `error`; everything else falls back. Limits (enforced by core at upload): archive ≤ 8 MiB, ≤ 512 frames, frame ≤ 1024×1024, decompressed size bounded (zip-bomb guard), PNG only, no path traversal, manifest ≤ 256 KiB.

**Baked variants.** Core converts a package into per-surface **baked blobs** (`nvav1`): header (magic, format, w×h, color mode, palette), animation table (name → frame index, ms, loop), and tightly packed frames (indexed 1/4/8-bit or RGB565, optionally RLE). The ESP32 stores the blob in a flash partition and reads frames through memory-mapped access, so avatar frames cost no RAM. PCs may also receive `rgba8` or the PNG sheet. Resolution choice: from `capabilities.screen`, core picks the closest authored variant ≤ the screen (or derives by integer scaling of `canvas` for pixel art), and a color mode in `capabilities.avatar.formats`.

### 10.4 Runtime events

`avatar.state {state, expression, seq, ttl_ms}`: idempotent "current state" snapshots, not deltas; `seq` orders them; `ttl_ms` returns the surface to `idle` if no update arrives (core crash safety). Rate-limited to 10/s per surface (coalesced). `avatar.motion {motion, loop}` for one-shots. On connect and on presence change core sends a snapshot. Only the **presence/engaged** surface receives live conversational states; other surfaces stay `idle` and get `notify` motions for silent mirrors.

### 10.5 Distribution and customization

| Step | Detail |
|------|--------|
| Upload | `nova avatar add <file>` (server CLI), or the nova agent via `avatar_install` when the user provides a file path (tier 1). Core validates, stores the original and its baked variants. |
| Assign | `nova avatar set <package> [--control <id>]`: global default or per control. Built-in default is a generic pixel-art face (`nova.default`) shipped in the core binary with 1-bit 32×32, 4-bit 64×64 and RGB565 128×128 variants. |
| Offer | In `hello_ack` and on assignment change core sends `avatar.offer` (variant, size, sha256) if the surface's `installed` list differs. |
| Fetch | The surface sends `avatar.fetch`; core streams the blob in `kind 0x02` frames; the surface verifies sha256, stores atomically, switches on completion. Failure leaves the previous avatar. |
| Fallback | If no package fits (no screen), states map to LEDs: `idle` dim, `listening` solid, `thinking` chase, `speaking` pulse, `error` red, `notify` blink, `confirm` amber pulse, or nothing if there are no LEDs. |
| Storage | `capabilities.avatar.storage_bytes` bounds what core offers; an ESP32 holds the active package plus the built-in default. |

## 11. Surfaces

### 11.1 PC app (Windows, user `win-desktop`), the first surface

| Aspect | Design |
|--------|--------|
| Process | Logon task / tray app in the interactive session; one instance. Separate from nova-client. |
| Audio | Capture/playback via the OS audio API (candidate crate `cpal`); Opus (candidate `opus` bindings) with PCM16 fallback. |
| Wake word | openWakeWord-style model (ONNX runtime candidate `ort`) on a low-priority thread. |
| UI | **Tauri** (ND28): a native window with avatar + text input + transcript; tray icon for mute and state. The webview (WebView2 on Windows) draws the avatar on a canvas from the baked variant; the Rust backend owns audio, wake word and the `nova-link` connection. It is a local window of the native app, not a served web UI (non-goal unchanged). |
| Text | The text box is a first-class input (`control.text.input`); same pipeline and same safety. |
| Network | `nova-link`: mTLS WebSocket to core, backoff 1-60 s, pairing as nova-client. |
| Unsafe | `#![forbid(unsafe_code)]` in own backend crate (D7); Tauri, audio and ONNX dependencies may use unsafe. |

### 11.2 ESP32 surface classes

| Class | Hardware | Behavior |
|-------|----------|----------|
| A | ESP32-S3 + PSRAM + mic + speaker + screen | Wake and voice, avatar and rendered information on screen, button optional; no text chat input. |
| B | ESP32-S3 + PSRAM + mic + speaker, no screen | Voice, LED avatar, spoken confirmations, short replies. |
| C | Small screen (OLED 128×64 mono) | Mono avatar variant (1-bit), minimal text. |
| Unsupported | No audio out, no screen, no LEDs | Rejected at hello (§5.3). Original ESP32 without PSRAM is not a target for wake word + TLS. |

No ESP32 is available for testing now. Consequences: the protocol and core are tested with a **simulated control** (a headless test client that declares ESP-like capabilities, small frames, small envelope limit, no screen) in CI; hardware validation is step E of §15 and every ESP-specific number below is an estimate to verify.

### 11.3 ESP32 constraints

| Area | Constraint and design response |
|------|--------------------------------|
| Memory | One TLS session costs ≈ 40-60 KB heap with mbedTLS (reduce `IN_CONTENT_LEN` buffers); wake-word arena ≈ 30-60 KB; pre-roll 0.5 s PCM16 16 kHz = 16 KB; jitter buffer 200 ms at 24 kHz = ≈ 10 KB; JSON buffer 4-8 KB. Frames of avatar live in flash (mmap), a full 240×240 RGB565 framebuffer is 115 KB so use PSRAM or partial blits. Hence capabilities `max_envelope_bytes` / `max_frame_bytes`, and core chunks text replies to fit. |
| TLS | **Deferred (OQC7).** The core profile is CNSA 2.0 (ML-DSA-87 client cert, pure ML-KEM-1024, TLS 1.3, AES-256-GCM-SHA384, phase-1 §5.4). An ESP32 cannot meet it today: the experimental ESP-IDF PQ support (`esp-pqc`) covers only ML-KEM-768 and ML-DSA-65, and mbedTLS TLS 1.3 client support is newer/less proven than 1.2. Options when hardware exists: wait for ML-KEM-1024/ML-DSA-87 on ESP-IDF, or a separate, explicitly lower-assurance control listener (decision by the user at that time). The earlier TLS 1.2 ECDHE-ECDSA proposal is withdrawn. |
| Time | Certificate validity needs a clock: SNTP at boot before dialing (core host can serve NTP; `hello_ack.server_time_ms` is informational). Without time the control stays `offline`. |
| Codecs | **PCM16 16 kHz mono is the mandatory baseline** (32 KB/s, fine on Wi-Fi). Opus encode on S3 at 16 kHz/20 ms/low complexity is feasible (≈ 20-30 % of a core) but optional (`codecs`). Core accepts and produces both and transcodes. Downlink TTS: PCM16 16 kHz or Opus 24 kHz. |
| JSON | Bounded parser within the size caps (Rust: `serde-json-core` or `serde_json`); unknown fields skipped. Sharing `nova-proto` (envelope and frame codec) with the firmware is desirable; whether it builds for the ESP target is to verify at step E. |
| Storage | Flash partitions for the active avatar blob, the built-in default, certificates/keys in NVS. Flash encryption and secure boot recommended (stolen device = valid identity, §12). |
| Pairing | Unpaired devices must not announce forever: pairing mode starts on first boot or a button hold and times out; the temporary listener uses mbedTLS server mode, so the flow stays identical. Wi-Fi credentials provisioning (serial, BLE, or captive portal) is outside this protocol and still open (OQC1). |
| Power / Wi-Fi | Reconnect backoff 1-60 s as everywhere; heartbeat interval from `hello_ack`; mic muted hardware switch reported via `control.mute`. |
| No screen | LED states (§10.5), confirmation by voice/button (§8.3), short spoken replies; core shortens replies for `screen: null`. |
| Language | **Rust on ESP-IDF** (`esp-idf-svc`, std; ND23). `forbid(unsafe_code)` is not attainable with IDF bindings or the C wake-word engines (microWakeWord/ESP-SR); unsafe is confined to thin FFI wrappers, protocol and conversation logic stay safe Rust. |

### 11.4 Wake word models

One phrase: "oye nova". Custom models must be trained:

| Surface | Engine | Plan |
|---------|--------|------|
| PC | **openWakeWord** (ONNX; training pipeline with synthetic speech) | Train one model with the phrase as positive class. Synthetic positives from Piper in Spanish and English voices plus augmentation (noise, reverb); the user's own recordings added; negatives: general speech, music, and the bare word "nova" and similar words; validate on the user's own voice and room. |
| ESP32-S3 | **microWakeWord** (TFLite Micro, streaming, small models) or **ESP-SR WakeNet** (Espressif custom word service) | Same training data; one model for the single phrase. microWakeWord is trainable locally; WakeNet customization is vendor-assisted. |

Acceptance targets (to measure, not promises): ≥ 90 % recall on the user's voice, ≤ 0.5 false accepts per hour in a living room with TV. A wake-word spike on PC comes before any other voice work (§15). The word "nova" is also an ordinary word, so false triggers are a real risk; the confirmation layer (§8) and the visible listening cue are the second line.

## 12. Security analysis

| Threat | Impact | Mitigation | Residual |
|--------|--------|------------|----------|
| Ambient or hostile audio ("oye nova, borra..." from a TV, a neighbor, a video) | A command the user never gave | Tier ≥ 2 confirmation, challenge for tier 3, wake-word thresholds, visible listening cue, bounded listen time | Tier 0/1 actions can still happen by accident (read-only or recoverable) |
| Mis-transcription | Wrong target | Readback from the structured action; confirmation shows the real target | User must pay attention |
| Prompt injection (a file, web page or remote agent output tells the nova agent to run something) | Brain executes attacker intent | Policy at tool boundary independent of the LLM; confirmation text generated by core; remote output is spoken as data, never routed to the router | Tier 0/1 side effects; unknown commands default to tier 2 |
| Rogue or stolen control (cert extracted from an ESP32) | Can talk to the brain = RCE via brain, bypassing confirmation by answering itself | Revocation (`nova node revoke`), flash encryption + secure boot recommended, `trust: restricted` per control, tier-3 channels limited (CLI/screen/button), rate limits, audit with control id | A fully trusted compromised control equals operator-by-voice; same class as phase-1 R1 |
| Node impersonating a control or vice versa | Privilege confusion | Role in cert and DB, per-kind ACL, exec target resolver, no role claims in hello (§4.2) | None known |
| Eavesdropping on audio | Privacy | mTLS only; no plaintext transport for audio; audio never persisted by default | LAN trust as phase 1 |
| Always-listening privacy | Constant recording | On-device wake word; nothing streams before it; hardware mute reported to core; core never requests audio on its own (listen only after `control.wake` or an announced follow-up/confirmation window) | A modified firmware could stream; that is a rogue-device case |
| Retention of transcripts | Sensitive text in the append-only audit log, which cannot be pruned | Audit stores utterance **digest and length**, not text; full transcripts go to a prunable `utterances` table (default 30 days) | Operator may disable transcript storage |
| Provider data egress | Audio sent to an external service | `external` flag, explicit allow for fallbacks, per-utterance provider audit | The user's own configuration choice |
| Avatar package as attack vector | Malicious archive (zip bomb, traversal, malformed PNG) | Data-only format, validation at upload with hard limits, parsing only in core, devices receive baked blobs with sha256, nothing executable | Parser bugs in image decoding; keep decoders minimal, `forbid(unsafe_code)` in own code |
| DoS (wake spam, huge frames, open streams) | Resource exhaustion | Frame and envelope limits, stream caps, rate limits per control, drop counters, STT budget | Local attacker with a valid cert |
| Tolerant parsing hiding limits | Silent removal of a restriction | §5.1: defaults and local ceilings, `crit`, positive-control tests | Reviewer discipline for new fields |
| Notification leak | A spoken message exposes content in a shared room | Spoken notices are short by default ("terminó la tarea en linux-1", ND30), detail only on request; `urgency`/`private` flag: private notifications are announced generically ("tienes un aviso") on voice and shown on screens; per-surface mirror `off` | Policy needs the user's tuning |
| Pairing a control | Same TOFU window as phase 1 (§4.4) | Same detection and recovery; ESP32 pairing mode time-limited | Same |

## 13. Failure and offline behavior

Policy consistent with phase-1 D11: nothing the user said is executed later by surprise.

| Situation | Behavior |
|-----------|----------|
| Core unreachable | Surface goes to local state `offline` (avatar/LED/title), keeps reconnecting (backoff 1-60 s). Wake-word detection may continue so the surface can answer locally with a pre-baked cue ("sin conexión"); **no audio is sent or buffered for later**. Text input is rejected visibly, not queued. |
| Core restart | Controls reconnect; focus and presence are restored from the database; pending confirmations are cancelled; undelivered notifications persist. The nova agent session is reattached by stored id. |
| STT provider down | Health check marks it unhealthy: `control.listen.reject{stt_unavailable}` at wake time (cue "no te entiendo ahora mismo"); if a fallback is configured, it is used transparently; text input still works. A failure mid-utterance discards the utterance and reports it. |
| TTS provider down | Fallback TTS if configured; else replies as text on screens; screenless: earcon + LED, and "reply available" in the pending list. Notifications degrade to silent. |
| Brain (Pi session) down | Core restarts or recreates it, telling the user ("estoy reiniciando mi cerebro"); queued utterance retried once. |
| Target node offline | Tool returns `offline` (D11); the brain says so; no queueing from voice unless the user explicitly asks to schedule (`--queue --ttl` style, tier-aware). |
| Remote session lost while focused | Focus returns to the nova agent with a notice; reattach attempted when the node returns; the user can re-attach by voice. |
| Surface disconnects mid-utterance or mid-confirmation | Utterance discarded (never executed); confirmation cancelled; `utterance_id` deduplicates a resent text input. |
| Presence surface offline | §6.5 (queue, silent mirrors, optional fallback speak). |
| Two surfaces wake together | §6.1 arbitration. |
| Clock missing/skewed on ESP32 | Stays offline until SNTP succeeds. |
| Overloaded core | `error: busy`/`rate_limited`; surface shows the cue; no unbounded queues. |
| Minor mismatch | Peer with lower minor: core avoids newer kinds; unknown kinds are tolerated (§5.1). Major mismatch: rejected with a visible "update needed". |

## 14. Data model additions (core SQLite)

Added through versioned migrations; the `nodes`/`certificates`/`pending_nodes` changes belong to phase 1.

| Table / change | Columns | Notes |
|----------------|---------|-------|
| `nodes` + | `role` (`node`/`control`, default `node`), `capabilities_json` (nullable) | One table for both roles; registry resolvers filter by role. `user_id` (default `operator`) for controls. |
| `pending_nodes` + | `app` (`client`/`control`), `role` (set at approve) | |
| `certificates` + | `role` | Matches `nodes.role`. |
| `focus` | `user_id` (PK), `kind` (`agent`/`session`), `node_id`, `session_id`, `title`, `since`, `set_by` | One row per user |
| `presence` | `user_id` (PK), `control_id`, `since`, `explicit` | |
| `tracked_sessions` | `node_id`, `session_id` (PK), `title`, `opened_by`, `watch`, `state`, `created_at` | Sessions the bridge watches for notifications |
| `notifications` | `id`, `user_id`, `kind`, `session_ref`, `text`, `urgency`, `private`, `created_at`, `expires_at`, `delivered_to`, `delivered_at`, `acked_at` | |
| `confirmations` | `id`, `user_id`, `control_id`, `action_json`, `digest`, `tier`, `state`, `created_at`, `expires_at`, `decided_at`, `method` | |
| `utterances` | `id`, `control_id`, `ts`, `source` (`voice`/`text`), `text`, `stt_provider`, `focus_target`, `expires_at` | Prunable; not part of the audit chain |
| `avatar_packages` | `id`, `version`, `name`, `sha256`, `size`, `path`, `builtin`, `uploaded_at` | Files on disk |
| `avatar_variants` | `package_id`, `variant`, `format`, `width`, `height`, `sha256`, `path` | Baked blobs |
| `avatar_assignments` | `scope` (`default` or control id), `package_id` | |
| `settings` + | Phrase sets, `presence_ttl`, follow-up secs, quiet hours, trusted commands | `speech.toml` stays a file |
| `audit_log` actions + | `control.utterance`, `control.wake`, `confirm.request/decision`, `focus.change`, `presence.change`, `speech.config`, `avatar.install` | Same hash chain; controls appear as `actor` |

## 15. Phasing

| Step | Content | When |
|------|---------|------|
| **A. Phase-1 groundwork** | Roles in pairing and certs; tolerant parsing + `protocol_minor` negotiation; binary frame codec; `capabilities` in `hello`; `nova-link` library extraction; role-aware registry. Details below. | Now, inside phase 1 (T1-T7) |
| B. nova-control, text first | Control gateway, conversation service, router, brain adapter, PC app with a text box, confirmations on screen, focus/presence, notifications (silent + text). Needs phases 2 (MCP) and 3 (sessions). | After phases 2-3 |
| C. Voice | Speech service + providers, PC wake word (openWakeWord training spike first), audio streams, TTS, follow-up window, voice confirmation. | After B |
| D. Avatar customization | Package format, baking, upload CLI, distribution; built-in default avatar ships with B/C as a fixed asset. | After C (default avatar earlier) |
| E. ESP32 | Firmware, microWakeWord/ESP-SR, LEDs, screenless confirmation, hardware validation. Simulated control exercises the protocol before hardware exists. | After D and when hardware is available |

### 15.1 What phase 1 must change now (per task)

| Task | Change implied by this design |
|------|-------------------------------|
| **T1** nova-proto (committed ff58dfa; follow-up commit) | Remove unknown-field rejection (`ENVELOPE_KEYS` check and payload `deny_unknown_fields`); unknown `type` decodes to an opaque `Message::Unknown`; `ErrorCode` and other enums gain an `Unknown` fallback; add `PROTOCOL_MINOR = 0`, `Hello.protocol_minor`, `Hello.app`, `Hello.capabilities` (tolerant optional), `HelloAck.accepted_minor/features/limits`, optional `Envelope.crit`; `Role` enum; binary frame codec (`kind`, `flags`, `stream_id`, `seq`, size caps); new error codes additively; replace strict-rejection tests with tolerance tests and a positive-control test per safety limit; the ENVELOPE_KEYS drift item of L5 becomes moot. |
| **T2** storage (reopened) | Add `role` to `nodes`, `pending_nodes` (`app`, `role`) and `certificates`; role in the persisted format (risk item 1); `exec_target` style lookups must filter by role. Other tables of §14 arrive later via migrations. |
| **T3** PKI | CNSA 2.0 (L15/L16): ML-DSA-87 keys and CA, SHA-384+, ML-KEM-1024 mTLS config (phase-1 §5.4, D17); the earlier ECDSA P-256 is superseded. Issue certs with SAN URIs `urn:nova:id:<id>` and `urn:nova:role:<role>`; verification extracts role and id; role in serial table; absent role = `node`. |
| **T4** transport | Gateway extracts role from the verified peer cert and enforces the per-kind ACL (§5.5); WebSocket binary messages pass to a frame handler; minor negotiation in the `hello` handler; envelope/frame/depth size limits; structure the dial/reconnect/hello logic as the reusable `nova-link` library; leave room for a second listener policy (OQC7). |
| **T5** pairing | `app` TXT record; `nova node approve --role`; refuse role/app mismatch; role in the bundle/cert; pairing client logic and Bound-state store live in the crate `nova-pair` (accepted deviation from `nova-link`) and are parametrized by app name (state dir, firewall rule name). |
| **T6** node operations | Router resolves exec/fs targets only for role `node`; absent limits mean node default, `0` invalid, local ceilings enforced and tested explicitly (tolerant-policy requirement). |
| **T7** CLIs | `nova node approve --role`, role column/filter in `node list/show`, help and docs; `nova-client` surface unchanged. |
| **T8** WSL bridge | No design change; the sub-client is a node and `child_nodes` stays node-only. |
| **T9** deployment | No change for phase 1; nova-control install (logon task, firewall rule) is documented with step B. |

## 16. Decisions, risks, open questions

### 16.1 Decision log

| ID | Decision | Rationale |
|----|----------|-----------|
| ND1-ND11 | See §3.1 | User-agreed architecture. |
| ND12 | Controls share the `nodes` table with a `role` column; roles are disjoint and enforced at the gateway, the registry resolver and the certificate (§4.2) | One pairing/cert/revoke path; no parallel identity system. |
| ND13 | Role is a URI SAN in an ML-DSA-87 client certificate (was ECDSA P-256; superseded by phase-1 D17) | Standard X.509; ESP32 compatibility is deferred (OQC7). |
| ND14 | All stream ids are allocated by core; binary frames have a 10-byte header | Simple, hardware-friendly, no base64. |
| ND15 | PCM16 16 kHz is the mandatory codec baseline; Opus optional | ESP32 simplicity, LAN bandwidth is ample. |
| ND16 | Deterministic router in core before the LLM for confirmation, cancel, presence, leave, aside | Safety and predictability of the few control phrases. |
| ND17 | Other surfaces get notifications silently (mirror), speaking only on the presence surface | No duplicate speech in several rooms, no information loss. |
| ND18 | Confirmation prompts are generated by core from the structured action; digest-bound, single-use, deny by default | Prevents LLM-shaped consent. |
| ND19 | Unknown shell commands from voice are tier 2 | Heuristic classification cannot prove safety. |
| ND20 | Avatar packages are data-only and baked by core into per-surface blobs | ESP32 memory, security. |
| ND21 | Audit stores utterance digests; transcripts live in a prunable table | Append-only log vs privacy. |
| ND22 | Failed or offline voice commands are never queued | Consistent with D11. |
| ND23 | ESP32 firmware is written in Rust on ESP-IDF (`esp-idf-svc`); Wi-Fi provisioning stays open (OQC1) | User answer L11 (esp_lang). |
| ND24 | A follow-up listening window without a wake word exists, default ~8 s, avatar shows `listening` throughout; bounded and configurable | User answer L11 (followup). Resolves OQC2. |
| ND25 | Voice-originated shell commands: confirm everything that is not read-only (allowlist) or on the trusted list | User answer L11 (shell_voice). Resolves OQC4; confirms ND19. |
| ND26 | Homelab is an Intel i5-8500, 16 GB RAM, no GPU. First speech provider is local on CPU: faster-whisper (int8, `small`/`base`) + Piper, voice language es-ES; an external provider stays optional and configurable | User answers L11 (homelab, speech_first, voice_lang). Resolves OQC5; sizing in §9.5. |
| ND27 | Summaries (remote output, notification detail) are written by the nova agent with the model | User answer L11 (summaries). Resolves OQC6. |
| ND28 | The PC app uses Tauri | User answer L11 (pc_ui). Resolves OQC8. |
| ND29 | Router phrases default to exactly the user's: leave "nova, salí" / "nova, volvé"; presence "oye nova, ahora estoy aquí"; cancel "nova, para" / "nova, cancela"; aside "nova, aparte, …" | User answer L11 (phrases). Resolves OQC10. |
| ND30 | Spoken notifications are short ("terminó la tarea en linux-1"); detail only on request | User answer L11 (privacy). Resolves OQC11. |
| ND31 | No quiet hours by default; the setting stays configurable. `presence_ttl` keeps its proposed 4 h default, configurable | User answer L11 (quiet hours). Resolves OQC12. |
| ND32 | Confirmed: other surfaces mirror notifications silently (ND17); wake word is "oye nova" (ND3, §11.4; updated 2026-12-26) | User answers L11 (mirror, wake_words). |

Phase 7 S3 update: the control configures Nova's own brain model and effort live once idle. Core persists successful selections and reapplies them before publishing a restarted brain ready. Failed startup application reports the actual current model, not an assumed default; clearing the saved selection remains possible offline.

### 16.2 Risks

| ID | Risk | Mitigation |
|----|------|------------|
| NR1 | Wake word quality for three custom Spanish/English phrases | Early PC spike; one multi-positive model; follow-up window reduces re-waking. |
| NR2 | Voice latency with local Whisper on the CPU-only homelab (i5-8500, ND26) | Provider abstraction, `base` instead of `small`, streaming, optional external provider, sizing in §9.5, measure before committing. |
| NR3 | Superseded: phase 3 session creation was unverified | Session bridge is built; see phase 3. |
| NR4 | Tolerant parsing silently dropping restrictions | §5.1 defaults/ceilings/`crit`/tests. |
| NR5 | ESP32 limits unproven without hardware | Simulated constrained control in CI; capabilities carry limits; hardware step last. |
| NR6 | Policy classifier misses a destructive command | Safe direction (unknown = confirm), trusted list, audit, tier-3 channels. |
| NR7 | Brain (LLM) cost/latency per utterance, now also per summary (ND27) | Router handles frequent phrases without the LLM; the spoken notification notice is a template and never waits for a model; model choice via phase 4. |

### 16.3 Open questions for the user

| ID | Question | Current lean |
|----|----------|--------------|
| OQC1 | ESP32 Wi-Fi provisioning method (serial / BLE / captive portal); the language is decided (ND23) | Decide when hardware exists |
| OQC3 | Superseded for session creation by the phase-3 bridge; how should permission prompts be relayed as future control confirmations? | Resolve with voice/confirmation design |
| OQC13 | Which of the two supplied avatar characters, “PabloGNU” or “Gentleman”, should be the default? | Undecided |
| OQC14 | How should the desktop avatar behave across multiple monitors, including changes to monitor layout? | Undecided |
| OQC7 | ESP32 cannot do the CNSA 2.0 profile today (esp-pqc: ML-KEM-768/ML-DSA-65 only, experimental). Wait for ML-KEM-1024/ML-DSA-87 on ESP-IDF, or a separate lower-assurance control listener (user decision, never a silent downgrade of the node listener) | Deferred until hardware exists |
| OQC9 | ESP32 OTA firmware updates (via core blob stream or external) | Later |

Resolved in this document: wire policy (ND11), brain location (ND6), confirmation of destructive actions (ND8), presence rule (ND7, §6.5); from the L11 answers: OQC1 language (ND23), OQC2 (ND24), OQC4 (ND25), OQC5 (ND26), OQC6 (ND27), OQC8 (ND28), OQC10 (ND29), OQC11 (ND30), OQC12 (ND31). Still open: OQC1 (provisioning only), OQC3 (permission relaying only), OQC7, OQC9, OQC13 and OQC14.

### 16.4 Review checklist

- [ ] Requirements quotes (§1) and coverage table are complete
- [ ] Roles, certificate role and disjointness (§4) match "la misma logica"
- [ ] Wire policy and binary frames (§5) are acceptable, including the safety-limit rules
- [ ] Focus, leave phrase, presence and silent mirroring (§6) match the intended behavior
- [ ] Destructive-action tiers and confirmation on screenless devices (§8)
- [ ] Speech provider model and agent-assisted setup (§9)
- [ ] Avatar package format (§10)
- [ ] ESP32 constraints and phasing (§11, §15)
- [ ] Open questions in §16.3 have an owner

## 17. v1 scope (Windows, text)

Phase 5 v1 includes streaming chat with the brain, the `⚑ N pendientes` attention indicator and attending items, and a session list/read/answer view. Voice waits for v2: wake/listen/speak frames, `confirm.*`, and core-driven `avatar.*` are not v1 capabilities. The v1 desktop avatar animates locally (§18). Earlier voice-first or confirmation-in-text phasing proposals in §15 are superseded by this scope.

The foundations already exist: identity, transport and ACL (role SAN, role storage, `node approve --role`, mTLS+WS listener and nova-link Dialer with control hello). The conversation layer is missing: `connection()` has no control branch, there are no `control.*` kinds, brain/attention/session services live only behind the operator Unix socket, and per-op authorization and attention push to controls do not yet exist. The Windows MSVC build of `aws-lc-sys` is unverified. See [phase 5](../../odd/tasks/phase-5.md) log L2.

Task order: T0 Windows native toolchain spike; T1 this design update; T2 control v1 protocol kinds; T3 transport-neutral core services; T4 control dispatch, authorization, audit and push; T5 control Rust library and integration tests; T6 Tauri tray and main window; T7 avatar and bubble design then implementation; T8 installation, pairing, live test and review. Details and dependencies are in [phase 5](../../odd/tasks/phase-5.md).

## 18. Windows app UX

- **Tray:** closing the main window hides it to the tray. Right-clicking the tray icon opens “Abrir”, “Pendientes” and “Cerrar app”; only “Cerrar app” quits. The icon changes when attention is greater than zero.
- **Main window:** tabs or sections for Chat, Pendientes and Sesiones provide the v1 views in §17.
- **Desktop avatar:** a small transparent, frameless, always-on-top window, draggable with its position remembered. Local frames use the two generated character images, “PabloGNU” and “Gentleman”; the default remains open (§16.3). Animation is local in v1; in v2 core drives state via `avatar.*`.
- **States:** idle breathes or blinks; thinking runs while the brain streams; speaking accompanies a short displayed reply; attention uses a gentle bounce or badge while pending > 0, never intrusive or noisy.
- **Bubble:** clicking the avatar opens an anchored comic speech bubble showing either the latest brain message with a text reply input, or an attention item (what the agent asks, with option buttons or an input) and a “later” action. Esc or an outside click closes it.
- **Accessibility:** provide options to hide the avatar or disable motion.

```mermaid
stateDiagram-v2
    [*] --> idle
    idle --> thinking: brain streams
    thinking --> speaking: short reply shown
    speaking --> idle: reply ends
    idle --> attention: pending > 0
    attention --> idle: pending cleared
    attention --> thinking: brain streams
    speaking --> attention: pending > 0
```

