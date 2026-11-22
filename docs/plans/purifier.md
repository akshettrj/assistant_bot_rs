# Air purifiers

The design of the `purifier` module: Philips Wi-Fi air purifiers controlled
over the LAN, with text commands, a live panel showing the air quality,
schedules and air-quality rules. The first version targets the AC0950 /
AC0951 (PureProtect Mini 900); other Philips models with local CoAP are a
key map away.

## Principles

- **Local only.** The purifier is reached with Philips' local encrypted CoAP
  protocol on UDP 5683; the cloud is only needed once, for the Air+ app's
  Wi-Fi setup. Models that only talk to the cloud (AC07xx) are out of scope.
- **The lights' shape.** The same layers as `lights`: a grammar shared by the
  text command and the panel's buttons, a device-agnostic model, a driver
  trait with a pool, a protocol implementation behind it, live panels,
  schedules and settings. Code that both modules need moves to a shared
  place instead of being copied (see [Shared code](#shared-code)).
- **Every button is a text command.** `/air <words>` and the panel build the
  same request, so the CLI and schedules reuse them.
- **The device is the truth.** The state shown is the one the purifier
  reports (it pushes changes made from its buttons or the app); writes are
  confirmed by the push that follows, not assumed.
- **Pure codecs.** The encryption and the key map (reported JSON ↔ model)
  are pure functions, tested without a device.

## Model

- **PurifierState**: power; the preset (auto, sleep, medium, turbo, or
  unknown with its raw value); the fan speed while in auto, when reported;
  child lock; beep; the display light (off, dim, on, auto, each only when the
  model has it); the timer (off or 1–12 h) and its remaining minutes;
  readings: PM2.5 (µg/m³) and the indoor allergen index (1–12); filters,
  each with a kind (pre-filter, main), hours remaining and total; the error
  bits; the model and firmware, for `/air info`.
- **PurifierChange**: optional power, preset, child lock, beep, display,
  timer; built by the grammar, applied by the driver, like `LightChange`.
- **Capabilities**: what a model supports (presets, display levels, timer,
  beep, which readings and filters), from its key map. The grammar rejects
  and the panel hides what the device can't do.
- **Air quality bands**, for the panel and the rules, from PM2.5: good
  (≤ 12), fair (≤ 35), poor (≤ 55), bad (≤ 150), very bad (> 150), each with
  an emoji (🟢 🟡 🟠 🔴 🟣). The thresholds are a setting.
- **Permissions**: the module is `Restricted`, like `lights`
  (`telegram.allowed_users.purifier`).

## Device

### Protocol

Ported from `aioairctrl` (betaboon's original and kongo09's fork) and
`philips-airctrl` (tinkerologie); no Rust crate exists.

- **Transport**: CoAP over UDP 5683, every request non-confirmable. Messages
  are encoded by a small codec of our own (`coap.rs`: header, token,
  Uri-Path, Observe, Max-Age, payload), as `coap-lite` would be a dependency
  for a few dozen lines; the socket is plain tokio UDP. The client must not
  drop messages it thinks are duplicates (the device reuses message IDs),
  and acknowledges confirmable ones.
- **Sync**: POST `/sys/dev/sync` with 8 random uppercase hex characters; the
  reply is the device's counter, 8 hex characters.
- **Encryption**: before each request the 32-bit counter is incremented; the
  key and IV are the two halves of `MD5("JiangPan" + counter_hex)` as an
  uppercase hex string, used as ASCII bytes; AES-128-CBC with PKCS#7; the
  frame is `counter_hex + ciphertext_hex + SHA256(counter_hex +
  ciphertext_hex)` in uppercase. Frames from the device are decrypted with
  their own counter. The digest is a checksum, not a secret: there is no
  per-device key to configure.
- **Status**: GET `/sys/dev/status` with Observe; bodies are
  `{"state": {"reported": {…}}}`. Max-Age (default 60 s) is how often the
  observation must be renewed.
- **Control**: POST `/sys/dev/control` with an encrypted
  `{"state": {"desired": {"CommandType": "app", "DeviceId": "", "EnduserId":
  "", …keys}}}`; the reply is plain JSON, `{"status": "success"}`.
  Anything else: re-sync and retry, at most 3 times.

Crates: `aes`, `cbc`, `md-5`, `sha2`, `hex` (all pure Rust, no system
libraries; all but `cbc` were already in the lock file, through `rustuya`).

### Reliability

The integrations agree on how these devices misbehave:

- **Silent observations.** The device drops an observation that isn't
  renewed, and sometimes stops pushing anyway. The driver re-registers every
  Max-Age and runs a watchdog: no frame for 3 × Max-Age tears the
  connection down, re-syncs and observes again, with a backoff (5 s doubling
  to 5 min) while the device is unreachable.
- **One client.** The device serves a single CoAP client; a second one (Home
  Assistant, another bot instance) evicts the first's observation. One
  socket per device carries both the observation and the writes, and the
  README says not to run another local integration alongside.
- **Corrupt frames.** Some firmware sends frames that fail the digest; they
  are logged and skipped, not treated as a disconnection.
- **Silent status reads.** Some firmware never answers a one-off read and
  only pushes on a change. If the first observation gets no frame within
  12 s, the connection registers again. If the spike shows that isn't
  enough, a no-op write (tinkerologie's "nudge") is the next step; it needs
  a known value to write, which a fresh connection doesn't have.
- **Clean teardown.** A connection is shut down once, by its owner task;
  rebuilding after a failure never closes the old socket twice (the bug
  philips-airctrl 1.5.0 fixed).

All of this lives in one connection task per device, which owns the socket
and serves the driver's requests over a channel, so the state machine is
testable against a fake device (below).

### The AC0950 key map

From kongo09's `PhilipsAC0950` and tinkerologie's `_CONFIG_AC0950`, matched
against a status dump from an AC0950/60 (firmware 0.3.3, Wi-Fi
`AWS_Philips_AIR_Combo@86`), then checked with `air watch` while pressing
its buttons (✓):

| Key      | Meaning                         | Values                                       | Dump |
| -------- | ------------------------------- | -------------------------------------------- | ---- |
| `D03102` | power ✓                         | 1 on, 0 off                                  | 1    |
| `D0310C` | preset ✓                        | 0 auto, 17 sleep, 19 medium, 18 turbo        | 0    |
| `D0310D` | fan speed ✓, set by the device  | 0 off, 1 low, 2 medium, 18 turbo; in auto it follows the air (1 or 2) | 3 |
| `D03103` | child lock                      | 1 on, 0 off                                  | 0    |
| `D03130` | beep                            | 100 on, 0 off                                | 100  |
| `D03105` | display light ✓ (`D03104` mirrors it) | 123 on, 115 dim, 0 off (the button cycles them); 101 auto per kongo09, not offered until seen | 123 |
| `D03110` | timer ✓                         | 0 off, 2–13 for 1–12 h (3 gave 120 min)      | 0    |
| `D03211` | timer remaining, minutes        | read only                                    | 0    |
| `D0312A` | index on the display            | 0 allergen, 1 PM2.5, 2 gas                   | 1    |
| `D03221` | PM2.5, µg/m³                    | read only                                    | 225  |
| `D03120` | indoor allergen index           | read only, 1–12                              | 9    |
| `D03240` | error bits                      | read only                                    | 0    |
| `D0520D` | pre-filter clean, hours left    | of `D05207`                                  | 670/720 |
| `D0540E` | main filter, hours left         | of `D05408`                                  | 4700/4800 |
| `D01S03` | name                            | from the app                                 |      |
| `D01S05` | model                           | `AC0950/60`                                  |      |
| `D01S12` | firmware                        |                                              |      |

The other keys in the dump are undocumented. They're kept in the raw
state for `/air raw`, which is the way to map new models and firmware.

A **key map** (`KeyMap`, like the lights' `Schema`) is plain data: the key
and value table of each field, plus the capabilities. `decode(reported) →
PurifierState` and `encode(change) → desired` are pure. A device's map is
chosen by `model` in its settings, or detected from `D01S05` on first
contact (`AC0950`, `AC0951` → `ac0950`). New models are new maps, with no
driver changes.

**Writing a preset**: tinkerologie writes `D03102` and `D0310C` only; kongo09
also writes `D0310D`. The buttons showed `D0310D` is the fan speed the
purifier picks itself (in auto it rose from 1 to 2 with the PM2.5), so the
key map writes `D03102` + `D0310C` and reads the preset from `D0310C`
alone. Writes from the bot are first tried in phase 4.

**Pushes are frequent**: while the PM2.5 moves, the purifier reports about
once a second, so posted panels must be throttled (see Live panels).

## Using it

- **`/air`** shows the panel. With words:

  ```
  /air on | off | toggle
  /air auto | sleep | medium | turbo
  /air lock | unlock
  /air display on | dim | auto | off
  /air beep on | off
  /air timer 2h | off
  /air status                 the state as text
  /air info                   model, firmware, filters, connection
  /air raw                    the reported keys, for mapping new models
  /air schedules | rules      see below
  /air bedroom turbo          with several purifiers, name one first
  ```

  A preset turns the purifier on.
- **The panel**:

  ```
  🌬 Bedroom: on, auto (fan 3)
  🔴 PM2.5 225 µg/m³ · allergen index 9
  🧽 pre-filter 93 % · main filter 98 %
  ⏲ timer off · 🔒 unlocked · 💡 display on

  [⏻ Off] [🔄]
  [🅰 Auto] [😴 Sleep] [◐ Medium] [🚀 Turbo]
  [🔒 Lock] [💡 Display ▸] [⏲ Timer ▸]
  [📅 Schedules] [🤖 Rules]
  ```

  The current preset's button is marked. An unreachable purifier only
  offers 🔄 Retry, as the lights do.
- **Live panels**: posted panels follow the device's pushes, as the lights'
  do. Readings change on nearly every push, and Telegram allows about one
  edit per second per message, so a change of the controls (power, preset,
  lock…) refreshes the panels at once, and a change of the readings only
  when its band changes or every `refresh_readings` (2 min) at most.
- **Alerts**, to `alert_chat` (`telegram.owner_id` by default; failures of
  schedules go to `telegram.error_logs_chat_id`, as the lights' do), each
  once until it clears: a filter below `filter_alert` (10 %), the pre-filter
  due for cleaning, an error bit set, the purifier unreachable for more than
  `unreachable_alert` (30 min).
- **CLI**: `assistant-bot air <words>`, like `light`; `air watch [name]`
  prints the pushes until interrupted, `air raw [name]` the reported keys.

## Schedules and rules

### Schedules

As in `/light`: an action at a time of day on some weekdays, with
`crate::scheduling`'s `Recurrence`. `/air schedule add night 23:00 sleep`,
`/air schedule add morning 07:30 mon-fri auto`, `... off`, `... timer 2h`.
Stored under `[modules.purifier.schedules.<name>]`.

### Rules

Rules react to the readings: **`when <reading> <above|below> <value> for
<duration> → <action>`**, e.g.

```
/air rule add boost when pm25 above 55 for 5m turbo
/air rule add calm when pm25 below 20 for 15m auto
/air rule add nightly between 23:00 07:00 only sleep
```

- **Hysteresis by pairs**: a rule fires once when its condition has held for
  its duration, and not again until the condition has been false for as
  long. A boost/calm pair never flaps.
- **Quiet hours**: a rule with `between … only` blocks the others in that
  window (sleep at night stays sleep however bad the air). Schedules still
  run.
- **Manual changes win**: a change made from the purifier, the app or a
  command pauses the rules for that purifier for `manual_hold` (1 h), as a
  manual change stops a fade.
- **Off means off**: rules don't turn on a purifier that's off, unless a
  rule's action says `on` explicitly.
- Evaluation is a pure function of the readings' history (kept in memory,
  the last hour), the rules and the clock, property-tested; the background
  task only feeds it pushes and applies what it returns.

## Settings

`[modules.purifier]`:

| Key                   | Default        | Runtime | What                                          |
| --------------------- | -------------- | ------- | --------------------------------------------- |
| `default`             | the only one   | yes     | the purifier when a command names none        |
| `devices.<name>`      |                | no      | `address`, optional `model` (detected)        |
| `schedules.<name>`    |                | yes     | easiest to add with `/air schedule add`       |
| `rules.<name>`        |                | yes     | easiest to add with `/air rule add`           |
| `bands`               | see above      | yes     | PM2.5 band thresholds                         |
| `manual_hold`         | 1 h            | yes     | how long a manual change pauses the rules     |
| `filter_alert`        | 10 %           | yes     | alert when a filter falls below               |
| `unreachable_alert`   | 30 min         | yes     | alert when unreachable for longer             |
| `refresh_readings`    | 2 min          | yes     | the most often a panel is edited for readings |
| `alert_chat`          | the owner      | yes     | where alerts go                               |

```toml
[modules.purifier.devices.bedroom]
# A DHCP reservation keeps it stable.
address = "192.168.1.60"
# Optional: the key map (ac0950), detected from the model if unset.
# model = "ac0950"
```

No secrets: the protocol has no per-device key.

## Shared code

`lights` grew pieces a second device module needs. Phase 1 moves them,
generic and unchanged in behaviour, to `src/devices/`, next to one new one:

- `pool.rs`: `DriverPool<C, D: ?Sized>`, one driver per configured device,
  rebuilt when its config changes;
- `live.rs`: `Panels`, the posted panels and their refresh (plus the
  throttle the purifier needs, unused by the lights);
- `alerts.rs` (new): "report once until it clears", which the lights can
  adopt later for unreachable bulbs.

The lights' tests move with them. What stays per module: the grammar, the
model, the drivers, the panels' text and buttons. Device schedules share
`crate::scheduling` already; their storage and `schedule add` grammar are
similar enough to share once both exist, which is left for after phase 5.

## Code layout

```text
src/devices/
  mod.rs, pool.rs, live.rs, alerts.rs     shared device code (phase 1)
src/modules/purifier/
  mod.rs              Module impl, routing, Reply
  command.rs          the /air grammar                              ┐
  model.rs            PurifierState, PurifierChange, Capabilities    │
  keymap.rs           KeyMap, the AC0950 map, decode / encode        ├ pure
  rules.rs            rules and their evaluation                     │
  schedule.rs         schedules and their grammar                    ┘
  driver.rs           PurifierDriver, FakePurifier
  philips/
    crypto.rs         key derivation, AES-CBC, frames, digest       pure
    coap.rs           the CoAP messages                              pure
    connection.rs     the per-device task: socket, renewal, watchdog, retries
    mod.rs            PhilipsPurifier: PurifierDriver
  panel.rs            panel, menus, callbacks
  automation.rs       schedules, rules, alerts, watchers
  settings.rs         PurifierSettings, RUNTIME_SETTINGS
src/cli.rs            `air`
```

## Testing

- **Crypto**: vectors computed independently with coreutils' `md5sum` and
  `sha256sum` and OpenSSL's `enc -aes-128-cbc` (a counter, a plaintext, its
  frame), checked in as constants; frames round-trip; a flipped character
  fails the digest.
- **CoAP**: hand-encoded messages against RFC 7252's layout; every message
  round-trips (property).
- **Key map**: the AC0950/60 dump above (without its device ids) decodes to
  the expected state; every change encodes to the keys the integrations
  write; unknown keys survive in the raw state; properties: decode ∘ encode
  is the identity on the writable fields.
- **Connection**: a fake purifier (`FakePurifier`) speaking the real
  protocol over an in-memory datagram link (the connection is generic over
  a `Dialer`/`Socket`, UDP in production), with knobs to go silent, ignore
  registrations, corrupt a frame, refuse writes or send confirmable
  notifications; tests on tokio's paused clock (deterministic: no real
  sockets racing the clock) that the connection renews, asks again,
  rebuilds after 3 × Max-Age, skips bad frames, acknowledges and retries
  writes after a re-sync.
- **Rules**: properties: a boost/calm pair fires at most once per crossing;
  nothing fires during a manual hold or quiet hours; evaluation only
  depends on its inputs.
- **Module**: handlers, panels (every button is a valid command; hidden
  buttons for missing capabilities), live refresh throttling and alerts
  through `FakePurifier`, on `memory_db()`, like the lights' tests.

## Nix

Nothing new is needed: the bot talks to the purifier, and the device's
replies and pushes come back on the same UDP flow, which the firewall's
connection tracking lets in (the renewals every Max-Age keep the flow
alive). The README notes it in case a stricter firewall drops them.

## Phases

Each phase ends with a pause for testing on the real purifier.

1. ✓ **Shared code**: `src/devices/` out of `lights`, no behaviour change.
2. ✓ **Spike and protocol**: `crypto`, `coap`, `connection`, the CLI's
   `air watch` and `air raw`. On the AC0950/60: status reads are answered,
   the buttons mapped the presets, fan, display and timer (see the key map),
   and an `air watch` ran for 58 minutes on one connection.
3. ✓ **Model and key map**: decode / encode, capabilities, the map adjusted to
   what the spike found.
4. ✓ **`/air`**: the grammar, the driver (a write waits up to 5 s for the
   report showing it), text replies, `status`, `info`, `raw`; the CLI's
   `air <words>`. To check on the device: that writing `D0310C` alone
   selects each preset, and the child lock and beep keys.
5. ✓ **Panel**: buttons, the display and timer pickers, live panels with the
   readings' throttle (`live.rs`; the bands are constants for now, a setting
   with the rules).
6. ✓ **Schedules**: `/air schedule …` and the schedules message; when they're
   due and their grammar are shared with the lights (`devices::schedule`).
7. ✓ **Rules and alerts** (`rules.rs`, `alerts.rs`, both pure, fed by the
   watcher). Two simplifications of the design above: instead of `between
   … only` rules blocking the others, each rule has its own optional
   `between` window (keep nights quiet by giving the boost rules a day
   window); and alerts go to the owner, with no `alert_chat` setting, and
   the bands stay constants.
8. **Docs**: README (done for `/air`), `config.example.toml`.

## Later

- Other Philips models: their key maps (kongo09's and tinkerologie's tables
  cover dozens), and the older generation's `pwr` / `om` / `pm25` keys.
- Readings history in the database, with `/air history` as a chart of the
  day's PM2.5 and the purifier's presets over it.
- Rules across modules: e.g. a light turning red while the air is bad.
- Purifiers from other makers (Xiaomi's miIO, Tuya ones through the lights'
  Tuya code) as more `PurifierDriver`s.
