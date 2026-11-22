# Media tools

The design of the `media` module: everyday file manipulation from Telegram.
The first version handles images (convert, compress, resize, crop, rotate,
strip metadata, inspect); audio and PDFs come later on the same engine.

## Principles

- **One encode.** Edits build a **recipe**, which is rendered once from the
  original with a single lossy encode at the end, so crop → resize → WebP
  loses no more quality than WebP alone.
- **The best tools, sandboxed.** The work is done by established programs
  (libvips, oxipng, exiftool; later ffmpeg, qpdf, Ghostscript, poppler) behind
  an `Engine` trait, run like `ClaudeCli` is: in an empty temporary directory,
  with a cleared environment, a timeout and a concurrency limit.
- **Every button is a text command.** As in `/light`, the panel's buttons and
  `/img <steps>` build the same recipe, and each result shows the command that
  makes it again.
- **Exact bytes out.** Results are sent as documents, never as photos, which
  Telegram compresses again.

## Model

- **Kind**: what a file is, detected from its bytes (not its name or MIME
  type): image now; audio and PDF later. Each kind has its recipe, its
  engine and its command (`/img`, later `/audio`, `/pdf`).
- **Input**: a Telegram file: `file_id` (to download it again at any time),
  `file_unique_id` (the cache key), name, size, and what probing found
  (format, dimensions, frames, colour space, whether it has EXIF or GPS).
  A recipe takes one or more inputs, so batches and "images → one PDF" later
  only add the collecting of an album.
- **Recipe**: what to do, in fixed slots applied in a fixed order (below).
  It is plain data (serde), parsed from text, edited by buttons and printed
  back as its canonical `/img` command.
- **Session**: a panel's state: its inputs, its recipe, the crop picker's
  state, its message and its owner. Stored, so buttons survive restarts.
- **Permissions**: the module is `Restricted`. Only a session's owner (and
  the bot's owner) may press its buttons; others get a toast.

## Images

### The recipe

Slots, each used at most once, always applied in this order:

1. **orient**: the EXIF orientation is always applied (`autorot`).
2. **rotate / flip**: 90, 180, 270; horizontal, vertical.
3. **crop**: one of
   - a ratio (`1:1`, `4:5`, `16:9`, `9:16`, `3:2`) anchored at the centre or
     **smart** (libvips' `smartcrop --interesting attention`);
   - an exact rectangle, `800x600+120+40`, in pixels of the rotated image;
   - edges trimmed by percentage, `top 10% bottom 5%`;
   - `trim`: uniform borders and letterboxing removed (`find_trim`, against
     the top left pixel's colour: it would take white);
   - a rectangle chosen with the picker (below).
4. **resize**: the longest side (`1080`), a percentage (`50%`), or `WxH`,
   fitted inside (the default) or filling and cropping (`fill`). Never
   enlarges unless asked (`up`).
5. **output**: the format (JPEG, PNG, WebP, AVIF, JPEG XL; the input's by
   default, HEIC becoming JPEG), then a quality or a target size, then the
   metadata: by default only the ICC profile is kept (`keep=icc`); `keep-meta`
   keeps everything.

Intermediate steps write libvips' own uncompressed `.v` format, so only the
output step is lossy.

### Compression

- **Quality**: `q80`; each format has a default (`defaults` setting). PNG is
  lossless: oxipng after libvips, or a palette (libimagequant) when a quality
  is given.
- **Target size**: `500kb`, `2mb`. A binary search over the quality, from 40
  to 95, at most 7 encodes, keeping the best that fits (for PNG: oxipng, then
  palettes of fewer colours). If even the lowest doesn't fit, the closest
  result is sent with **↘️ Also shrink to fit**, which adds a resize; the bot
  never changes the dimensions unasked.

### The crop picker

Telegram has no way to drag a box, so the picker nudges one:

- The preview is the whole image at ≤ 1280 px with everything outside the
  crop dimmed and a rule-of-thirds grid inside, swapped in place with
  `edit_message_media`. The caption gives the rectangle (`812×812 @ 140,60`).
- Buttons: move ← ↑ → ↓, grow, shrink, a step cycling 1 % / 5 % / 10 %, an
  aspect lock (free or a preset), start from smart or centre, ✅ Use this
  crop (writes it to the recipe), ❌ back.
- **Buffered**: a press updates the session and the caption's numbers right
  away; the preview re-renders 1.5 s after the last press, presses in between
  folding into one render (Telegram allows about one edit per second per
  message). 🔄 Preview renders now.
- The geometry (nudging, clamping to the image, keeping a locked ratio) is
  pure and property-tested.

### Info

`/img info` (and ℹ️ on the panel): format, dimensions, frames, size, colour
space and profile, and an EXIF summary (camera, lens, exposure, date, 📍 if
there's a location). **📋 Full EXIF** posts every tag from exiftool
(`-j -G1 -a`), grouped, in an expandable blockquote, or as a `.txt` file
past Telegram's 4096 characters.

### Inputs

- Images sent as files are used as they are. Photos are accepted with a note:
  "Telegram compressed this photo; send it as a file for the original
  quality."
- Animated GIF and WebP stay animated when the output can animate (GIF and
  WebP: libvips' AVIF saver writes stills), else the first frame is used,
  with a note. An animation is split into its frames, each gets the same
  steps, and they are joined again (`arrayjoin`), which keeps the delays and
  the loop count. Smart crops look at the first frame, so every frame is
  cropped alike.
- SVG is rasterized, with external loads turned off. TIFF works; camera RAW
  (nixpkgs' libvips has libraw) and video are out of the first version.
- `max_pixels` (100 MP) is checked from the header, before decoding.

## Using it

- **Private chats**: every image the user may process gets a panel (unless
  another module wants it first: a photo captioned `/ai` stays with trips, so
  `media` routes after `trips`).
- **Groups**: only `/img` replying to a file, or as a file's caption.
- **`/img`** alone (replying to a file, or as its caption) opens the panel;
  with steps it renders right away:

  ```
  /img webp q80
  /img crop 1:1 smart 1080 webp 300kb
  /img crop 800x600+120+40 png
  /img crop top 10% bottom 5%
  /img crop trim
  /img rotate 90 flip h
  /img 50% keep-meta
  /img info | exif
  ```

  Steps may come in any order; the recipe applies them in its own. Without a
  file, `/img` replies with its usage.
- **The panel**: the input's summary, the recipe so far, and a row per slot
  (🔄 Rotate, ✂️ Crop ▸, 📐 Resize ▸, 🖼 Format ▸, 🗜 Quality/size ▸, 🏷
  Metadata), ℹ️ Info, ✅ Apply, ❌ Close.
- **Results**: a document captioned with the change and the command:
  `1.8 MB → 214 KB (−88 %) · 1080×1080 WebP` · `/img crop 1:1 smart 1080 webp
  q80`, with a panel of its own to keep working on the result.
- **Limits**: the hosted Bot API downloads up to 20 MB and uploads up to
  50 MB; bigger files are refused with that reason. A local `telegram-bot-api`
  (`telegram.bot_api_url`) would raise both, later.

## Engine

nixpkgs' libvips (8.18.6 at the locked revision) has every format above:
libheif (HEIC, AVIF), libjxl, libwebp, cgif, librsvg, libimagequant, lcms2,
libexif, and `keep=icc` (8.15+). It also has poppler and libraw, for PDF
pages and camera RAW later.

- `tool.rs`: a `Runner` for external programs: the program from
  `tools.<name>` (default: found on `PATH`), an empty temporary directory,
  `env_clear` (only `PATH` kept), stdout and stderr captured, `timeout`,
  `kill_on_drop`. `Jobs` lets `max_concurrent` jobs run at once, shared by
  every kind and read on each start, so a change applies to the next job. A
  missing program is an error naming the setting.
- **Loaders**: nixpkgs' libvips falls back to ImageMagick (and other
  loaders not meant for untrusted files) for what it doesn't recognize.
  `VIPS_BLOCK_UNTRUSTED` would also block libvips' own `.v` files and the
  SVG and JPEG XL loaders, so instead the format is recognized from the
  bytes in Rust, unknown files are refused, and each file is decoded with
  its own format's loader by name (`vips jpegload …`), never by libvips'
  guess.
- `ImageEngine` trait: `probe`, `render(recipe, inputs) → outputs`,
  `preview(crop)`, `exif`. `Vips` implements it with `vips`, `vipsheader`,
  `oxipng` and `exiftool`; `FakeImageEngine` records calls for the tests.
  Audio and PDFs get their own engine traits over the same `Runner`.
- **Cache**: originals and their preview copies on disk, keyed by
  `file_unique_id`, in `cache_dir` (systemd's `CACHE_DIRECTORY` for the
  service, else the user's cache directory), evicted least recently used past
  `cache_size`. A preview never downloads the original again.

## Settings

`[modules.media]`:

| Key              | Default      | Runtime | What                                         |
| ---------------- | ------------ | ------- | -------------------------------------------- |
| `defaults`       | see below    | yes     | qualities per format, output format, metadata |
| `max_concurrent` | 2            | yes     | jobs at once, the rest queue                 |
| `max_pixels`     | 100 000 000  | no      | the largest image accepted                   |
| `timeout`        | 60 s         | no      | per program run                              |
| `cache_dir`      | see above    | no      |                                              |
| `cache_size`     | 500 MB       | no      |                                              |
| `tools.<name>`   | from `PATH`  | no      | `vips`, `vipsheader`, `oxipng`, `exiftool`   |

Default qualities: JPEG 85, WebP 80, AVIF 50, JPEG XL 75.

## Storage

```text
media_sessions  id, chat_id, message_id?, owner_id, json, created_at, expires_at
```

The JSON is the session's state: its inputs (each with the Telegram file id,
the cache key, the name and the probe, so the panel shows the file without
probing it again) and the recipe. One column rather than several, like the
trips drafts', so that the picker's state and batches add fields, not
migrations.

Sessions expire after 48 h and are cleaned by a background task. Callback
data is only `media:<session id>:<action>` (64-byte limit). A result's 🎛
button is `media:edit`: it opens a panel on the message it is under, with no
session until then.

## Code layout

```text
src/modules/media/
  mod.rs              Module impl, routing
  settings.rs         MediaSettings, RUNTIME_SETTINGS
  kind.rs             Kind, detection from the bytes
  tool.rs             Runner: sandboxed external programs
  cache.rs            the disk cache
  session.rs          sessions over the database, no Telegram
  image/
    recipe.rs         Recipe, its slots, canonical command        ┐
    grammar.rs        `/img` text → Recipe                         ├ pure
    geometry.rs       crops, ratios, picker nudges                 │
    search.rs         target-size search                           ┘
    engine.rs         ImageEngine, Vips, FakeImageEngine
    panel.rs          panel, picker, callbacks
    command.rs        /img
src/db/entities/media_sessions.rs, src/db/repositories/media.rs,
migration/m…_create_media_sessions.rs
nix/module.nix      media.enable, media.packages.*
```

## Testing

- Properties (`proptest`): crops stay inside the image and keep a locked
  ratio; nudges are undone by the opposite nudge; a recipe printed and parsed
  again is the same recipe; the target-size search returns the best quality
  that fits, given a fake size function.
- Handlers, panels and the picker's buffering through `FakeImageEngine`, on
  `memory_db()`, with tokio's paused clock for the debounce.
- `Vips` against small fixtures (JPEG with EXIF and GPS, PNG, animated GIF,
  HEIC, SVG) in `checks.tests` and the dev shell, which have the tools;
  skipped with a message when a tool is missing.

## Nix

`services.assistant-bot.media.enable` (default on) sets `modules.media.tools`
to the programs of libvips, oxipng and exiftool, by their store paths rather
than the service's `PATH`, and sets `CacheDirectory`; `media.packages.<tool>`
overrides each, and oxipng and exiftool may be `null`. The dev shell and
`checks.tests` get the same tools.

## Phases

Each phase ends with a pause for testing on Telegram.

1. **Engine** (done): `Sandbox`, `Jobs`, `Kind`, `ImageEngine` + `Vips`
   (probe, render), the cache. Animated crops work per frame.
2. **Recipe** (done): slots, grammar, canonical command, geometry,
   target-size search.
3. **`/img <steps>`** (done): download, render, reply with the result. The
   dev shell, `checks.tests`, the README and `config.example.toml` got their
   parts early; the NixOS options remain for phase 7.
4. **Panel** (done): sessions table, the panel and its slot menus,
   private-chat panels, ⌨️ typed values, 🎛 on results. ↘️ Also shrink to
   fit is a note for now (add a resize), not a button.
5. **Crop picker** (done): previews (`ImageEngine::preview`: sRGB, flattened
   on white, at most 1280 px, the rest dimmed to 35%, a frame and a thirds
   grid drawn in place), nudges, 🎯 Smart (`ImageEngine::focus`), and
   `Debounce` folding presses into one preview 1.5 s after the last. The
   picker's state is `State::picker` (serde default, so older sessions still
   load); it is its own photo message, answered with `media:<session>:p…`.
6. **Info** (done): `metadata.rs` reads tags with exiftool (`-json
   -groupNames1 -coordFormat %+.6f`, without the System, File and ExifTool
   groups, which only describe the cached copy), shared by every kind;
   `image/info.rs` sums them up (camera, exposure, date, 📍 with an
   OpenStreetMap link) and lists them by group, as an expandable quote or a
   `.txt` past 3800 characters. Without exiftool, info shows what the probe
   knows and says so.
7. **Nix and docs** (done): `services.assistant-bot.media.enable` (on by
   default) sets `modules.media.tools.*` to the packages' programs
   (`media.packages.{vips,oxipng,exiftool}`, the last two nullable) and adds
   `CacheDirectory`, which the bot finds through `CACHE_DIRECTORY`; the dev
   shell and `checks.tests` have the same tools.

## Later

- **Batches**: an album collected by its `media_group_id` into one session,
  one recipe for every file, results as an album (or a zip).
- **Audio** (ffmpeg): convert (MP3, Opus, M4A, FLAC, WAV), bitrate or target
  size, trim, loudness normalization, voice notes (OGG Opus), audio from a
  video.
- **PDF** (qpdf, Ghostscript, poppler): compress, merge, split and extract
  pages, rotate pages, images → PDF, pages → images, remove a password, OCR.
- Stickers (512 px WebP) as one more image output.
- A local Bot API server for files past 20 MB.
