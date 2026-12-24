# remarkable-studio

Standalone pure-Rust real-time painting studio for native reMarkable v6 `.rm` artwork.

## Development commands

- `just setup` fetches locked Cargo dependencies.
- `just run [args]` starts the live local painting server and browser viewer.
- `just cli <args>` executes any CLI subcommand (`paint`, `view`, `sample`, `undo`, `redo`, `export`, `status`, `mcp`).
- `just fmt` formats this package; `just lint` runs strict all-target Clippy (`-D warnings`).
- `just test` runs unit, integration, and doc tests; `just coverage` enforces at least 90% line coverage.
- `just glossary [CODE...]` photographs the visual glossary again, all entries or the named ones; `just glossary-check` checks its entries, captures, source paths, and media without a browser.
- `just check` runs formatting, the glossary check, Clippy, tests, and coverage without modifying files.
- `just clean` removes ignored reinstallable targets declared in `.cleanup`.

## Contracts and boundaries

- Keep `unsafe_code = "forbid"` and zero PDFium or C/native dependencies (`remarkable-render` with `default-features = false`).
- Every painted stroke must synthesize to a real native v6 `.rm` stroke through `remarkable-ink` and render through `remarkable-render` so live browser previews, cropped vision feedback, and exported `.rm` files match physical Paper Pro hardware 1:1.
- The painting DSL operates in normalized top-left grid coordinates (`x` in `0..1000`, `y` proportional `0..height_grid`) mapped cleanly into centered native `.rm` coordinates (`[-width/2, +width/2] x [0, height]`).
- Persist every committed painting batch, undo, and redo in the session's append-only JSONL journal so sessions recover deterministically and timelapse playback can render any historical revision `0..=N`.
- Keep agent responses compact and token-efficient: return concise 1-line receipts by default, downscale full-canvas previews (default `max_dim = 512`), and support auto-cropped dirty-region views with numbered grid overlays.
- Use isolated temporary directories and ephemeral `127.0.0.1:0` servers in tests; never leave running daemons or temp files behind.
- Codes such as `S01` refer to entries in `glossary/site/entries.js`; `glossary/captures.mjs` names their source. In the same commit as an interface change, run `just glossary CODE...` for the changed parts, look at the new pictures and correct the text. Give a new part an entry and a capture. For a removed part, delete its entry, capture and media, and add its code to `retired`. Never renumber or reuse a code.
