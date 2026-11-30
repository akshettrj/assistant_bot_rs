# Deliveries

The design of the `deliveries` module: following food and grocery orders
from the links the delivery apps share, with a live card per order in
Telegram and a message at the moments that matter (picked up, arriving,
delivered). The providers are Zomato, Blinkit and Bistro (all three
Eternal's apps, read from their APKs below); Swiggy, Zepto and others are
more providers behind the same trait, with no changes to the module.

## Principles

- **Links in, cards out.** Posting a tracking link (`https://zoma.to/t/…`)
  in an allowed chat starts tracking it; the bot answers with a card it
  keeps up to date until the order is delivered or cancelled. Works for the
  owner's orders and for links friends share.
- **Providers are plugins.** Everything app-specific (recognising its links,
  logging in, fetching an order, reading its JSON) is a `Provider`. The
  module only knows the provider-agnostic `OrderSnapshot`.
- **The apps' private APIs.** None of these apps publishes a tracking API,
  and their links don't work on the web (`zoma.to/t/…` answers a 301 to the
  home page, even logged in: the link only means something to the app). The
  bot calls the API the app uses, with the app's headers and the owner's
  login. That is against the apps' terms and may break with any app update;
  see [Risks](#risks).
- **Pure parsing.** Snapshots are read from the providers' JSON by pure
  functions, tested on responses captured from real orders (anonymised).
  Status changes are a pure diff of two snapshots.
- **Survive restarts.** Tracked orders and the providers' logins are in the
  database; a restart picks the polling up where it was.
- **Private by default.** Responses carry addresses, phone numbers and the
  rider's name. They're never logged above `trace`, and the fixtures are
  scrubbed (made-up names, addresses and numbers).

## Model

- **OrderRef**: the provider and its id for the order (Zomato: the tab id),
  parsed from a link.
- **OrderSnapshot**: what one fetch says:
  - the status: `Placed`, `Preparing`, `PickedUp`, `Arriving`, `Delivered`,
    `Cancelled`, or `Unknown(raw)`, plus the provider's own headline and
    subtitle ("Arriving in 12 mins", "Order is being prepared");
  - the ETA, when given (a time or "in N min");
  - the restaurant or store: name, image;
  - the rider, once assigned: name, location, how far they've come;
  - the restaurant's and the destination's locations, for the map;
  - when to ask again (the provider's polling interval), and whether the
    order is final.
- **OrderEvent**: what changed between two snapshots: `StatusChanged(from,
  to)`, `RiderAssigned`, `EtaChanged` (by more than `eta_slack`),
  `Delivered`, `Cancelled`. `events(old, new)` is pure.
- **Provider** trait:

  ```rust
  trait Provider: Send + Sync {
      fn id(&self) -> &'static str;                 // "zomato"
      fn parse_link(&self, url: &Url) -> Option<OrderRef>;
      async fn fetch(&self, order: &OrderRef, account: &Account)
          -> Result<OrderSnapshot, FetchError>;
      fn login(&self) -> Option<&dyn LoginFlow>;    // OTP, token refresh
  }
  ```

  `FetchError` tells apart *retry later* (network, 5xx), *log in again*
  (401, expired token) and *gone* (unknown or expired order), so the poller
  backs off, asks the owner to log in, or stops.
- **Permissions**: `Restricted`, like `lights` and `purifier`
  (`telegram.allowed_users.deliveries`), as fetching uses the owner's
  account.

## Zomato

From the Android app, version 20.0.7 (`com.application.zomato`), read with
`jadx`. Everything below is to be confirmed on a live order (phase 1).

### Links

- `https://zoma.to/t/<code>` (and `zomato://t/<code>`,
  `zomato://delivery/<code>`): the deep-link router passes the first path
  segment straight to the tracking screen ("Crystal") as its **tab id**.
  So `PxGjqMly` is very likely the tab id itself, with no resolving step.
- `zomato://resolve_link?id=…&uuid=…`: other shared links, resolved by
  `POST /gw/social/sharing/resolve-link` with `{reference_id, uuid,
  location}` into `{status, success_action_list}`, whose `deeplink` actions
  the app then follows. A fallback if a `/t/` code turns out not to be a
  tab id.
- The app treats `zomato.com`, `zoma.to` and their subdomains as its own;
  other paths (`/r/`, `/u/`, `/review/`) aren't orders and are ignored.

### Fetching an order

- **Full**: `POST https://api.zomato.com/v2/order/crystal_v2` (the server
  may name another URL), form-encoded:
  - query: `tab_id`, `source` (`deeplink`), `can_show_app_rating_blocker=0`,
    `has_user_rated_current_version=1`, `is_push_permission_asked=1`,
    `is_push_permission_enabled=1`, plus the app's common parameters;
  - body: `postback_params` (from the previous response's `order_details`,
    empty at first), `has_explorer_ended`.

  The response's `response` has `header_data` (`title`, `subtitle1..3`:
  the status line and the ETA), `order_details` (`res_name`, `res_image`,
  `polling_data.polling_time`, `mqtt_data.subscriber_channel`),
  `map_data.markers[]` (`type`, `latitude`, `longitude`,
  `distance_covered`: rider, restaurant, home), `timeline_data.states[]`,
  `polling_config` and `android_live_activity` (the flat key/value payload
  of the app's live notification, likely the easiest place for the status
  and the ETA).
- **Light**: `GET order/crystal/status` (query: the tab id and the common
  parameters) answers `{response: {status, aod_data}}`. If it carries
  enough (the status, the ETA), the poller uses it and calls the full one
  only when the status changes.
- **Live**: the app also subscribes to MQTT on
  `order_details.mqtt_data.subscriber_channel`. Polling is enough for a
  card; MQTT is for later.

### Headers

Without the app's headers the API answers `401 {"message": "web clients
are not allowed"}`. The app sends (`zcommons/search/db/a.java`):

| Header                  | Value                                            |
| ----------------------- | ------------------------------------------------ |
| `X-Zomato-API-Key`      | a constant in the app                            |
| `X-Zomato-Client-Id`    | a constant in the app (one for prod, one for dev) |
| `X-Zomato-App-Version`  | the version code, `1710020070` for 20.0.7        |
| `X-Zomato-UUID`         | the app install's id, made once and kept         |
| `X-Zomato-Access-Token` | the logged-in user's token                       |
| `User-Agent`            | `&source=android_market&version=…&device_manufacturer=…&app_version=…` |

The constants are settings (below), so that a new app version can be
followed without a release. They aren't checked into the repo:
`config.example.toml` says where to find them.

### Logging in

The app's login is OAuth on `accounts.zomato.com`
(`zomato/loginkit/oauth/OauthLoginService`): a login challenge, then
`login/phone` sends an OTP, `user_login/verify` checks it, then the consent
step and an access token with a refresh token (`refreshAccessToken`). The
bot runs the same steps once, from Telegram, and refreshes the token
itself after that. No Play Integrity token is attached to the login, but
the app embeds Akamai's bot manager, which may challenge logins from a
server: if it does, the fallback is pasting a token taken from a rooted
phone or an emulator (`/deliveries login zomato token <token>`).

Whether a shared link can be fetched with *any* account, or only by the
person who ordered, is the first thing to check: the app opens shared
links for logged-in recipients, so any account is expected to work.

### The web app (what's built)

As for Blinkit, the mobile API's secrets can't be had, so the provider uses
**zomato.com with the owner's browser session**, captured on a live order
(scrubbed fixtures in `zomato/fixtures/`). The site is behind Akamai, but a
replayed session over HTTP/2 is let through.

- **Login**: `/deliveries login zomato curl <Copy as cURL>` of any
  `zomato.com/webroutes/…` request. `zat` is the login cookie; the CSRF
  cookie `csrf` is sent back as `x-zomato-csrft`.
- **Orders**: `GET /webroutes/user/orders?page=1` →
  `entities.ORDER.<orderId> {hashId, deliveryDetails {deliveryStatus,
  deliveryLabel, deliveryMessage}, summarySection.crystalPageUrl}`.
  `deliveryStatus` 1 not placed, 2 confirmed, 3 en route, 4 delivered;
  `crystalPageUrl` is set only while the order is live. `/track zomato`
  follows the live ones; a finished order's outcome is read here.
- **One order**: `POST /webroutes/postOrder/pollCrystalData`, form
  `hashIds=<hashId>` (the page also sends the previous `postbackParams`;
  not needed) → `crystalData`: `orderDetails.status` (the state code),
  `orderStatusData` (title "ARRIVING IN", subtitle1 "11 mins", subtitle2
  the status line, subtitle3 a note), `mapData.markers` (`destination`,
  `source`, `rider`) and `mapData.paths[].polyline` (the road, encoded),
  `items.RIDER_INFO_ID[0].title` (the rider's name). The web page shows no
  map ("download the app") but the data has it all.
- **Codes seen**: `CONFIRMED` → `IN_KITCHEN_RIDER_NOT_ASSIGNED` →
  `IN_KITCHEN_RIDER_ASSIGNED` (rider marker appears) →
  `IN_KITCHEN_RIDER_ARRIVED` (rider at the *restaurant*: Ready) →
  `ON_THE_WAY` → at the door the code stays `ON_THE_WAY` but the lines
  turn to "Arriving soon" / "<rider> is at your location" (Arriving) →
  `DELIVERED` ("Delivered at <address>", no rider or route; the order
  list also says delivered). Any other codes are mapped by name.
- The tracking page is `/<city>/<restaurant>/order/<hashId>`; the share
  link `zoma.to/t/<code>` is taken to carry the same code.

## Blinkit and Bistro

Read from Blinkit 18.43.0 (`com.grofers.customerapp`) and Bistro 2.55.0
(`com.blinkit.bistro`). The two apps are one codebase (the same
`com.blinkit.quickdelivery` packages, routes and headers) on different
hosts, so they're **one provider implementation, configured twice**
(`BlinkitFamily { app, api_base, link_hosts, … }`), not two copies. They
also embed Zomato's tracking screen ("Crystal") and login kit.

| | Blinkit | Bistro |
| --- | --- | --- |
| API | `https://api2.grofers.com` | `https://bistro-api.blinkit.com` |
| Scheme | `blinkit://`, `grofers://` | `bistro://` |
| Web | `blinkit.com` | `bistro.blinkit.com` |
| Short links | `b8.to`, `blinkit.link`, `link.blinkit.com` | `b8.to`, `link.blinkit.com`, `link.bistro.ltd` |
| AppsFlyer | `blinkit.onelink.me` (`/9ngH`, `/z75u`), `blinit.onelink.me` | `bistro.onelink.me` (`/RgTe`) |

### Links

The manifests claim the hosts above with prefixes like `/s/`, `/b/`,
`/bln/` (Blinkit) and `/bo/`, `/bst/` (Bistro), but which shape a shared
*tracking* link has isn't in the code: the short and OneLink hosts are
resolved by the server (AppsFlyer's `deep_link_value`, or a redirect).
Phase 1 follows a real shared link's redirects to find out. Whatever it
resolves to, the app opens tracking at the `crystal_track_order` route,
whose query parameters (`order_id`, …) become the request body below, so
the link carries the order id itself.

### Fetching an order

- **Full**: `POST /v1/layout/crystal_track_order` (also
  `layout/crystal_track_order_page`), with a JSON body of the link's
  parameters (`order_id` and whatever else the link has). The response,
  `TrackOrderWidgetsResponse`, is a server-built page: `order_id`,
  `external_order_id`, `order_details`, `objects` (the page's widgets: the
  status and ETA are in them), `actions`, `refresh_interval` (the polling
  interval) and `subscribers` (the push channels, as Zomato's MQTT).
  Reading the status out of the widgets is the parser's work, from
  fixtures.
- **Light**: `v5/carts/{cart_id}/order_status`, if the cart id is in the
  first response.
- **Fallback**: `/v1/layout/degraded_track_order`, the page the app shows
  when the full one fails.

### Headers

The headers are set in `quickdelivery/network/preferences/base/a.java`:
`app_client: consumer_android`, `auth_key` (an app constant from the host
app), `app_version` (the version code), `version_name`, `rn_bundle_version`,
`host_app`, `app_flavor`, `lat`/`lon` (the delivery address's location),
`device_id`, `session_uuid` and the user's `access_token`, plus device
metrics (`cpu-level`, `screen_density`, …) that are sent as fixed values.
As for Zomato, the constants are settings, never in the repo.

### Logging in

`v1/login/config` and `v1/actions/start_otp_flow` (phone OTP). There are
hints that one Eternal login reaches the others: Bistro has
`v2/accounts/login_with_blinkit`, both have
`v2/accounts/delegation_token`, and both ship Zomato's OAuth kit
(`accounts.zomato.com`). If a Zomato login can be traded for a Blinkit
and a Bistro token, `/deliveries login` logs into all three at once;
otherwise each logs in on its own. Phase 1 tries the delegation first.

### The web app (what's built)

The app's token can't be had on the owner's devices (pinned certificates,
no root, an iPhone), so the provider uses **the web app with the owner's
browser session**, captured on a live order (scrubbed fixtures in
`blinkit/fixtures/`):

- **Login**: `/deliveries login blinkit curl <Copy as cURL>` in a private
  chat (or a `.txt` captioned so). Every header is kept (`access_token`,
  web `auth_key`, `device_id`, `lat`/`lon`, the cookie with Cloudflare's
  `__cf_bm`), the message is deleted, and the login is checked by listing
  orders before it's stored. `Set-Cookie`s are merged back after each call.
  A 401/403 means *log in again*.
- **Orders in progress**: `POST /v1/layout/order_history` →
  `snippets[].tracking.common_attributes {order_id, order_status,
  deeplink grofers://track-order?cart_id&order_id}`. `/track blinkit`
  follows them, and so does a short link that can't be resolved.
- **One order**: `POST /v1/layout/crystal_track_order?cart_id&order_id`
  (body `{}`; the web page is `/account/orders/track/<cart>/<order>`).
  While live, the `crystal_map_snippet_v2` has the status line (`title`),
  the ETA (`expanded_subtitle`) and the map markers (`destination`,
  `source`, `rider`; `0,0` = unknown). Polling: `page_actions[polling]`
  (10 s).
- **Lifecycle seen**: "Order is confirmed" (APPROVED) → "Packing your order"
  (PICKING_STARTED; the rider marker appears, at the store) → "Order is on
  the way" → ETA "Almost at your doorstep" (title unchanged: Arriving) →
  "Be ready to collect your order" (Arriving) → delivered: the map snippet
  is gone, `order_status` DELIVERED, "Order arrived in 20 minutes".
- Bistro's web host is assumed to mirror Blinkit's (unverified).

## Using it

- **A link** posted in an allowed chat (alone or in a message): the bot
  replies with the card. `/track <link>` does the same anywhere the module
  is allowed.
- **The card**:

  ```
  🛵 Spice Route · Arriving in 12 min (by 20:41)
  Picked up 20:22 · Frank is 1.8 km away
  ✓ Placed 20:01 · ✓ Preparing · ✓ Picked up · ◻ Delivered

  [🔄 Refresh] [📍 Rider] [🛑 Stop]
  ```

  Edited in place as snapshots change (no notifications). A new message is
  sent, replying to the card, for the events worth a notification: rider
  assigned, picked up, arriving (ETA under `arriving_within`), delivered,
  cancelled. A delivered or cancelled card shows the final state and loses
  its buttons.
- **📍 Rider**: sends the rider's position as a Telegram live location,
  moved with `editMessageLiveLocation` at each poll, stopped on delivery.
- **`/track`** with no link lists the orders being tracked, with their
  cards' links; **`/track stop <n>`** stops one.
- **`/deliveries login zomato`** (owner, private chat): asks for the phone
  number, then the OTP; `/deliveries accounts` shows which providers are
  logged in and until when; `/deliveries logout zomato`.
- **CLI**: `assistant-bot deliveries fetch <link>` prints the snapshot, and
  `--raw` the provider's JSON (for spikes and new fixtures);
  `assistant-bot deliveries login zomato`.

## Polling

One background task owns the tracked orders:

- each order is polled at the provider's interval (`polling_time`),
  clamped to `poll_min`..`poll_max` (10 s..2 min);
- errors back off (doubling to `poll_max`); *log in again* pauses every
  order of that provider and messages the owner once; *gone* stops the
  order with a note on its card;
- an order stops when final, when stopped from its card, or after
  `max_tracking` (4 h) without being final;
- card edits are skipped when the text didn't change, and kept under
  Telegram's one edit per second per message.

The posted-cards bookkeeping is `devices::live::Panels`, keyed by order
instead of device: it already tracks posted messages and skips needless
edits. As it isn't about devices any more, phase 3 moves it to
`src/live.rs` (no behaviour change), with `devices` re-exporting it.

## Storage

Two tables (one migration):

- `delivery_orders`: id, provider, order ref, chat and card message, who
  asked, status, the last snapshot (JSON, for the diff after a restart),
  the next poll, created, finished. Finished orders are kept for
  `/track history` later and pruned after 30 days.
- `delivery_accounts`: provider, the tokens (access, refresh, expiry), the
  install's UUID, updated. Secrets in the database are a first for the bot:
  they're kept out of `/config` and the logs, and the README says the
  database file is now sensitive.

## Settings

`[modules.deliveries]`:

| Key                       | Default   | Runtime | What                                         |
| ------------------------- | --------- | ------- | -------------------------------------------- |
| `poll_min`, `poll_max`    | 10 s, 2 min | yes   | bounds on the providers' polling intervals   |
| `max_tracking`            | 4 h       | yes     | stop an order that never finishes            |
| `arriving_within`         | 5 min     | yes     | when to send the "arriving" message          |
| `eta_slack`               | 5 min     | yes     | ETA changes smaller than this aren't news    |
| `map`                     | true      | yes     | the card is a map photo when positions exist |
| `map_refresh`             | 30 s      | yes     | redraw the map at most this often            |
| `map_tiles`               | OSM       | no      | the `{z}/{x}/{y}` tile URL                   |
| `zomato.web_base`         | zomato.com | no     | the web app (a proxy)                        |
| `blinkit.auth_key`        |           | no      | overrides the session's web `auth_key`       |
| `blinkit.web_base`        | blinkit.com | no    | the web app (a proxy)                        |
| `bistro.*`                |           | no      | as Blinkit's                                 |

## Code layout

As built:

```text
src/modules/deliveries/
  mod.rs              Module impl, DeliveriesState (providers, tile cache), Env
  model.rs            OrderRef, OrderSnapshot, LatLon, OrderStatus, events()        pure
  links.rs            all three apps' links → OrderRef                              pure
  provider.rs         Provider (fetch, discover, account_from_session), Fetched
  session.rs          WebSession: replayed headers, Set-Cookie merge               pure
  curl.rs             "Copy as cURL" → WebSession                                   pure
  web.rs              WebClient: a request as the browser, refusals told apart
  polyline.rs         Google's encoded polyline → points                            pure
  card.rs             the card's text, caption and buttons                          pure
  map.rs              Viewport (pure), TileSource + HttpTiles, render → PNG
  poll.rs             the poller, posting/editing cards, live location
  commands.rs         /track, /deliveries, links in messages, buttons
  settings.rs         DeliveriesSettings, RUNTIME_SETTINGS
  zomato/mod.rs       ZomatoProvider (web API)
  zomato/parse.rs     user/orders and pollCrystalData → refs, snapshot             pure
  zomato/fixtures/    scrubbed responses from a live order
  blinkit/mod.rs      BlinkitProvider (web API), configured for Blinkit and Bistro
  blinkit/parse.rs    order_history and crystal_track_order → refs, snapshot       pure
  blinkit/fixtures/   scrubbed responses from a live order
src/db/repositories/deliveries.rs, migration/src/m20261130_000001_create_deliveries.rs
```

The map is a 640×400 PNG of OpenStreetMap tiles with the store (orange),
the rider (green), home (blue) and the route between them (the road, when
the provider sends one as a polyline, as Zomato does), drawn with
`tiny-skia`; the card becomes a photo once positions are known, its
caption carries the attribution, and it's redrawn when the rounded
positions change (at most every `map_refresh`). 📍 shares the rider as a
Telegram live location, moved each poll and stopped on delivery.

## Testing

- **Links**: every link shape above, with and without query strings and
  trailing slashes, and look-alikes that must not match (`zomato.com.evil`,
  `/r/` links).
- **Parsing**: captured `crystal_v2` and `crystal/status` responses for
  each status of a real order (scrubbed), decoding to the expected
  snapshots; unknown statuses survive as `Unknown(raw)`; missing optional
  blocks don't fail the parse.
- **Events**: properties: `events(s, s)` is empty; a sequence of snapshots
  yields each status change once; `Delivered` is final.
- **Poller**: `FakeProvider` on tokio's paused clock: intervals are
  clamped, errors back off, *log in again* pauses and notifies once,
  orders stop when final or after `max_tracking`, and a restart resumes
  from the database without re-sending events.
- **API client**: against a local HTTP server, the headers and parameters
  sent, and the mapping of 401 / 404 / 5xx to `FetchError`.

## Risks

- **Terms and the account.** Calling the private API as the app breaks
  Zomato's terms; the worst case is the owner's account being flagged or
  blocked. Polling stays gentle (the app's own intervals, one order at a
  time per link) and the module is off until the owner logs in.
- **App updates.** Endpoints, parameters and the JSON move with app
  versions. The headers are settings, the parser tolerates missing blocks,
  and `deliveries fetch --raw` makes refreshing fixtures quick.
- **Bot detection.** Akamai may challenge the login or the API from a
  server's IP; the token-paste fallback covers the login, and nothing
  covers the API if it does: that is what phase 1 finds out.

## Phases

Each phase ends with a pause for testing on a real order.

1. ~~**Structure and the pure core**~~ ✅ (2026-11-30): `model.rs`,
   `links.rs` (all three apps' links), `provider.rs` (the trait +
   registry), `settings.rs`, `card.rs`, the shared `parse.rs`, the DB
   tables + migration + repo, the `Module` impl with `/track`, link
   detection, the poller, and a paste-a-token `/deliveries login`. The
   `zomato` and `blinkit` (also Bistro) providers do the real request; the
   response parsers are best-effort until phase 2. Compiles, 27 unit tests
   pass, clippy-clean. `config.example.toml` documents the settings.
2. **Spike + parsers, on the next live order of each app**. ✅ for
   **Blinkit** (2026-11-30): the web API captured over a whole order, an
   exact parser against the fixtures, the cURL login, order discovery
   (`/track blinkit`), the map card and the rider's live location (55
   tests). ✅ for **Zomato** (2026-11-30): the web API captured on a live
   order through delivery, a parser keyed on the state codes, the road
   route drawn from its polyline, `/track zomato`, the cURL login; checked
   live with the bot's own client. Still to do: Bistro's web host;
   end-to-end runs from the bot.
3. **The OTP login flow** (`login.rs` per provider) so logins don't need a
   pasted token; try the Blinkit-family delegation from a Zomato login.
4. **Events and the rider's live location**; move the posted-cards
   bookkeeping to `live.rs` if it earns its place.
5. **Docs**: README (the CLI is still to add).

## Later

- **More providers**: Swiggy and Instamart (likely one family, as Blinkit
  and Bistro are), Zepto. Each needs the same reading of its app as above,
  in a section of this file, and a `Provider`.
- **MQTT**: Zomato's push channel instead of polling, for the rider's
  position in real time.
- **History**: `/track history`, the orders of the month and how late they
  were.
- **Orders without links**: the owner's active orders found from their
  account (`order/history`), tracked without sharing a link.
