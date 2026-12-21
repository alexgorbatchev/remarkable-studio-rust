`remarkable-studio` is a real-time, token-efficient painting studio for native reMarkable v6 `.rm` artwork with a live watchable browser canvas, timelapse replay, compact painting DSL, CLI, and MCP JSON-RPC server.

# Showcase

100% pure native reMarkable Paper Pro v6 strokes authored through the painting DSL (zero raster tracing or image pixel sampling):

## The Great Wave off Kanagawa

| [Painting generator](examples/great-wave.py) · [Download The Great Wave (.rm)](docs/assets/great-wave.rm?raw=true) |
| :---: |
| ![The Great Wave off Kanagawa rendered from 15,855 native .rm strokes](docs/assets/great-wave.png) |
| Paper Pro landscape · 15,855 strokes · 125,352 points · 2,922,347 bytes |

Reproduce it locally:

```sh
uv run examples/great-wave.py > .tmp/great-wave.dsl
remarkable-studio --session .tmp/great-wave paint --profile paper-pro --orientation landscape --file .tmp/great-wave.dsl
remarkable-studio --session .tmp/great-wave export -o .tmp/great-wave.rm
remarkable-studio --session .tmp/great-wave view --mode full --max-dim 1024 -o .tmp/great-wave.png
```

## Twilight Kyoto

| [Painting generator](examples/twilight-kyoto.py) · [Download Twilight Kyoto (.rm)](docs/assets/twilight-kyoto.rm?raw=true) |
| :---: |
| ![Twilight Kyoto shin-hanga rendered from 22,522 native .rm strokes](docs/assets/twilight-kyoto.png) |
| Paper Pro portrait · 22,522 strokes · 116,453 points · 3,296,784 bytes |

Reproduce it locally:

```sh
python3 examples/twilight-kyoto.py > .tmp/twilight-kyoto.dsl
remarkable-studio --session .tmp/twilight-kyoto paint --profile paper-pro --orientation portrait --file .tmp/twilight-kyoto.dsl
remarkable-studio --session .tmp/twilight-kyoto export -o .tmp/twilight-kyoto.rm
remarkable-studio --session .tmp/twilight-kyoto view --mode full --max-dim 1024 -o .tmp/twilight-kyoto.png
```

## Mona Lisa

| [Painting source](examples/mona-lisa.dsl) · [Download Mona Lisa (.rm)](docs/assets/mona-lisa.rm?raw=true) |
| :---: |
| ![Full-color Mona Lisa rendered from 17,083 native .rm strokes](docs/assets/mona-lisa.png) |
| Paper Pro portrait · 17,083 strokes · 104,594 points · 2,721,090 bytes |

Reproduce it locally:

```sh
remarkable-studio --session .tmp/mona-lisa paint --profile paper-pro --orientation portrait --file examples/mona-lisa.dsl
remarkable-studio --session .tmp/mona-lisa export -o .tmp/mona-lisa.rm
remarkable-studio --session .tmp/mona-lisa view --mode full --max-dim 1024 -o .tmp/mona-lisa.png
cmp .tmp/mona-lisa.rm docs/assets/mona-lisa.rm
```

## Night Shift

**Original artwork by Astra (OpenAI Codex, GPT-6.3 Astra)** · [Painting source](examples/night-shift.dsl)

> “I’m drawing a night watchman on a pier, holding a lantern up to a cat the size of the headland. I’ll use the lantern and the cat’s gaze to make the scale readable.”

![A watchman lifts a lantern to a moonlit cat with the Big Dipper on its forehead and waves curling through its fur.](docs/assets/night-shift.png)

> “I wanted to draw the moment something impossibly large becomes curious about something impossibly small. The cat wears the Big Dipper, and its fur dissolves into the tide.”
>
> — Astra, artist of *Night Shift*

[Download Night Shift (.rm)](docs/assets/night-shift.rm?raw=true) · Paper Pro portrait · 4,454 strokes · 23,594 points · 652,269 bytes

Run these commands from the repository root to rebuild the native page and PNG preview in a fresh session. The two `cmp` commands print nothing when both files match the published artwork byte for byte.

```sh
session=$(mktemp -d ./night-shift.XXXXXXXX)
remarkable-studio --session "$session" paint --profile paper-pro --orientation portrait --file examples/night-shift.dsl
remarkable-studio --session "$session" export -o "$session/night-shift.rm"
remarkable-studio --session "$session" view --mode full --max-dim 1024 -o "$session/night-shift.png"
cmp "$session/night-shift.rm" docs/assets/night-shift.rm
cmp "$session/night-shift.png" docs/assets/night-shift.png
```

## Push Showcase Pages to a reMarkable Device

Test any showcase `.rm` directly on hardware using `remarkable`:

```sh
# Landscape notebook (The Great Wave)
remarkable doc create --title "Studio Showcase - Landscape" --pages 1 --orientation landscape --evidence .tmp/showcase-landscape.json
remarkable doc push "Studio Showcase - Landscape" docs/assets/great-wave.rm --page 0 --replace

# Portrait notebook (Twilight Kyoto, Mona Lisa, Night Shift)
remarkable doc create --title "Studio Showcase - Portrait" --pages 3 --orientation portrait --evidence .tmp/showcase-portrait.json
remarkable doc push "Studio Showcase - Portrait" docs/assets/twilight-kyoto.rm --page 0 --replace
remarkable doc push "Studio Showcase - Portrait" docs/assets/mona-lisa.rm --page 1 --replace
remarkable doc push "Studio Showcase - Portrait" docs/assets/night-shift.rm --page 2 --replace
```

# What It Does

- **Real-time watchable canvas:** Runs a local HTTP + WebSocket studio viewer where every stroke batch renders live as it arrives, with layer summaries, live hover `(x, y)` coordinates + `#hex` eyedropper, and one-click `.rm` / PNG export.
- **Timelapse replay & undo/redo:** Records every painting batch, undo, and redo in an append-only `journal.jsonl` so you can scrub or play back any revision `0..N` from blank canvas to finished painting and roll back mistakes cleanly.
- **Token-efficient painting DSL:** Replaces verbose JSON with a compact line-based syntax (`use`, `layer`, `s`, `l`, `dot`, `arc`, `grad`, `oval`, `poly`, `undo`, `redo`) on a normalized `0..1000` top-left coordinate grid with sticky brush state and inline `#hex` color/width/taper overrides.
- **On-demand vision feedback:** Returns 1-line text receipts by default and renders compact downscaled PNGs (`512px` full page or `384px` auto-cropped around the edited region) with an optional numbered `0..1000` coordinate grid overlay so agents read exact coordinates directly off the image.
- **Native Paper Pro fidelity:** Synthesizes real v6 `.rm` strokes via [remarkable-ink](https://github.com/alexgorbatchev/remarkable-ink-rust) and rasterizes them with [remarkable-render](https://github.com/alexgorbatchev/remarkable-render-rust) (`default-features = false`, zero PDFium or C dependencies), so live previews and exported `.rm` files match physical Paper Pro hardware 1:1.
- **CLI + MCP server:** Drives live or offline sessions from the terminal or exposes `studio_paint`, `studio_view`, `studio_sample`, `studio_undo`, `studio_redo`, `studio_status`, and `studio_export` over standard MCP stdio JSON-RPC.

# How It Works

1. Start a live canvas (`remarkable-studio serve`) or launch the MCP server (`remarkable-studio mcp`), then open the printed local URL in a browser to watch strokes land in real time.
2. Send compact DSL batches (`remarkable-studio paint` or `studio_paint`) using sticky brush settings and `0..1000` grid coordinates.
3. Inspect full or auto-cropped previews with `--grid`, sample existing colors with `sample`, undo/redo revisions freely, and export a ready-to-push native `.rm` file (`remarkable-studio export -o painting.rm`).

# How it Really Works

- Grid coordinates map `x` linearly across `0..1000` and `y` proportionally across `0..grid_height` (`1333.3` for portrait Paper Pro / rM2, `1777.8` for portrait Paper Pro Move, `750.0` for landscape Paper Pro) directly into reMarkable's center-origin native `.rm` space.
- `grad`, `oval`, and `poly` synthesize dense overlapping opaque `Paintbrush` strokes (with smooth RGB interpolation and organic jitter) so base tones and 3D sfumato forms cover seamlessly without scanline gaps or concentric target rings.
- Every `serve` instance writes `<session>/session.json` with its local URL so subsequent CLI `paint`, `undo`, `redo`, and `status` commands automatically attach to the running live viewer and broadcast WebSocket updates; when no server is running, commands operate directly against `<session>/journal.jsonl`.
- `unsafe_code = "forbid"` is enforced crate-wide, and `remarkable-render` runs without the `pdf` feature so builds require zero native C libraries or PDFium downloads.

# Installation

```sh
cargo install --git https://github.com/alexgorbatchev/remarkable-studio-rust.git
```

# Quick Start

Start a live browser canvas in one terminal:

```sh
remarkable-studio --session ./my-painting serve --profile paper-pro --title "Portrait Study" --port 3845
```

Paint batches from another terminal (watch them appear live at `http://127.0.0.1:3845`):

```sh
remarkable-studio --session ./my-painting paint --view full --grid -o preview.png --dsl '
  use paintbrush w=42 layer=bg
  grad 0,0 1000,550 #6c866c #c4c694
  layer subject
  oval 480,380 140,180 #7a4f25 #e6c278 rot=-4 soft=0.8
  s calligraphy #381e10 w=6 410,340 440,332 470,342
'
remarkable-studio --session ./my-painting sample 480,380
remarkable-studio --session ./my-painting export -o painting.rm
```

Run as a standard MCP stdio server (also launches a live watchable browser viewer on an ephemeral port printed to stderr):

```sh
remarkable-studio --session ./my-painting mcp --profile paper-pro --title "Live MCP Canvas"
```

# Painting DSL Reference

Commands are separated by newlines or `;`. Lines starting with `# ` or text after `//` are comments.

| Command | Syntax | Description |
| :--- | :--- | :--- |
| `use` | `use [tool] [#hex\|name] [w=<n>] [t=<0..1>] [p=<0..1>] [flat[=on\|off]] [tol=<0..12>] [max_pts=<n>] [wp=<a:b[:c]>] [pp=<a:b[:c]>] [layer=<name>]` | Updates sticky brush state, constant-ink `flat` mode, simplification tolerance, point cap, and longitudinal width/pressure profiles. |
| `layer` | `layer <name> [show\|hide\|clear\|top\|bottom]` | Selects or manages named layers. |
| `clip` / `unclip` | `clip x1,y1 x2,y2 \| clip poly ... \| clip spline ... [inset=auto\|<n>] \| clip cut rect\|poly\|spline\|oval\|off \| unclip` | Brush-aware geometric clipping (rectangles, polygons, smooth closed splines) plus subtractive negative-space cutouts (`clip cut`). |
| `union` | `union [overrides] [#c1] [#c2] [angle=<deg>] [outline=#hex] [ow=<n>] [res=<n>] [fill=off] ... end` | Merges overlapping `blob`, `poly`, `oval`, `rect`, `stamp`, `stamp along`, and `sub`/`cut` cavity shapes into a seamless compound silhouette with unified fill and crisp outer/hole ink outlines. |
| `stamp` | `stamp def <name> ... end` / `stamp <name> x,y [...]` / `stamp along <name[:w],...> x1,y1 ... [count=] [spacing=] [sp_jitter=] [normal_jitter=] [rot_jitter=] [scale_jitter=] [scale=] [scale_end=] [align=tangent\|upright] [warp=] [flip_alt]` | Reusable multi-stroke stamps placed individually or distributed along splines with tangent alignment, weighted variants, variable-density jitter, and coherent 2D warp registration. |
| `s` / `spline` | `s [overrides] x1,y1 x2,y2 [x3,y3 ...]` | Smooth Catmull-Rom curved brushstroke (miniature marks preserve viable dab geometry). |
| `l` / `line` | `l [overrides] x1,y1 x2,y2 [...]` | Crisp straight polyline stroke. |
| `dot` / `dab` | `dot [overrides] x,y [r=<n>]` | Short expressive dab (pupils, catchlights, stars). |
| `arc` | `arc [overrides] cx,cy r start_deg,end_deg` | Circular arc stroke. |
| `glaze` / `air` | `glaze [overrides] x1,y1 x2,y2 [...]` | 3-pass coaxial Gaussian-feathered soft brush for smooth sfumato blending. |
| `grad` / `wash` | `grad [overrides] x1,y1 x2,y2 #c1 #c2 [angle=<deg>] [rows=<n>]` | Seamless multi-stroke painterly gradient wash with adaptive straight-line simplification. |
| `oval` / `sfumato` | `oval [overrides] cx,cy rx,ry [#outer] [#inner] [rot=<deg>] [soft=<0..1>]` | Seamless 3D-lit feathered painterly oval form. |
| `poly` / `fill` | `poly [overrides] x1,y1 x2,y2 x3,y3 ... [#c2] [angle=<deg>]` | Seamless painterly polygon fill (solid or 2-color gradient). |
| `blob` / `shape` | `blob [overrides] x1,y1 x2,y2 x3,y3 ... [#c2] [angle=<deg>] [outline=#hex] [ow=<n>]` | Smooth closed Catmull-Rom organic shape fill with optional crisp calligraphy ink outline. |
| `hatch` / `shade` | `hatch [overrides] x1,y1 x2,y2 x3,y3 ... [spacing=<n>] [angle=<deg>] [cross=<deg>]` | Clipped directional or cross-hatched graphite/charcoal/ink tonal shading. |
| `grain` / `woodblock` | `grain [overrides] x1,y1 x2,y2 \| poly x1,y1 ... [#c2] [angle=<deg>] [density=<0..1>] [len=<min:max>] [tone=<0..1>] [seed=<n>]` | Native seeded woodblock grain texture with direction-aware broken fiber strokes and tonal variation. |
| `ribbon` / `band` | `ribbon [overrides] x1,y1 ... \| x1',y1' ... [#c2] [rows=<n>] [err=<n>] [outline=#hex] [ow=<n>]` | Variable-width tapered gradient band smoothly interpolated between two local-chord-error-subdivided Catmull-Rom guide splines. |
| `striate` / `flow` | `striate [overrides] x1,y1 ... \| x1',y1' ... [#c2] [count=<n>] [spacing=<n>] [err=<n>] [w0=<n>] [w1=<n>]` | Parallel curved flow/striation strokes interpolated between two local-chord-error-subdivided guide splines with color ramp, width taper, and longitudinal `wp=`/`pp=` profiles. |
| `undo` / `redo` | `undo [n]` / `redo [n]` | Rolls back or re-applies `n` revisions. |

Supported tools: `paintbrush` (`brush`/`pb`), `calligraphy` (`cal`), `pencil` (`pen`), `mechanical-pencil` (`mech`), `fineliner` (`fine`), `ballpoint` (`ball`), `marker`, `highlighter` (`hi`), `shader` (`sh`), `eraser` (`er`).

# Options & Flags

Global option: `--session <dir>` (`-s`, default `.remarkable-studio`).

| Subcommand | Key Flags | Purpose |
| :--- | :--- | :--- |
| `serve` | `--profile`, `--orientation`, `--title`, `--port` | Runs the live local web viewer and REST/WebSocket API. |
| `paint` | `--dsl`, `--file`, `--view none\|full\|auto\|crop:x,y,w,h`, `--grid`, `--max-dim`, `--out` | Applies a DSL batch to the live server or offline journal. |
| `view` | `--mode`, `--grid`, `--max-dim`, `--rev`, `--layer`, `--compare`, `--grayscale`, `--diff`, `--sheet`, `--output` | Renders a full, cropped, timelapse, sight-size comparison, or multi-crop contact sheet PNG. |
| `sample` | `x,y ...` | Eyedropper returning live composited `#rrggbb` colors. |
| `undo` / `redo` | `[count]` | Steps backward or forward through the journal timeline. |
| `export` | `--output`, `--rev` | Writes a valid native v6 `.rm` file. |
| `status` | `--exact` | Prints live viewer URL, revision, layer counts, estimated bytes, and optional exact serialized `.rm` bytes. |
| `mcp` | `--profile`, `--orientation`, `--title`, `--port` | Runs the MCP JSON-RPC 2.0 server over stdio with a live viewer. |
