set dotenv-load := false

default:
    @just --list

# Prepare development dependencies
setup:
    cargo fetch

# Run the live painting studio web server
run *args:
    cargo run -- serve {{ args }}

# Launch the live studio behind devhost (forwards flags like --detach or --local)
live *args:
    cargo build --release --locked
    devhost start {{ args }}

# Run any CLI subcommand
cli *args:
    cargo run -- {{ args }}

# Build all targets
build:
    cargo build --all-targets --locked

# Run unit, integration, and doc tests
test:
    cargo test --all-targets --locked
    cargo test --doc --locked

# Apply formatting
fmt:
    cargo fmt --all

# Fail on unformatted files without rewriting them
fmt-check:
    cargo fmt --all -- --check

# Run strict Clippy across all targets
lint:
    cargo clippy --all-targets --locked -- -D warnings

# Enforce 90% line coverage
coverage:
    cargo llvm-cov --all-targets --locked --fail-under-lines 90

# Photograph the glossary's entries again, all or by code (needs ffmpeg and Playwright's Chromium)
glossary *args:
    cargo build --release --locked
    npm ci --prefix glossary --no-audit --no-fund
    node glossary/refresh.mjs {{ args }}

# Check that glossary entries, captures, source paths, and media agree
glossary-check:
    node glossary/refresh.mjs --offline

# Validate without modifying files
check: fmt-check glossary-check lint test coverage

# Remove ignored, reinstallable outputs and expired scratch files
clean:
    #!/bin/sh
    set -eu
    git config --no-includes --file .cleanup --list >/dev/null
    targets=$(git config --no-includes --file .cleanup --get-all clean.path) || test "$?" -eq 1
    printf '%s\n' "$targets" | while IFS= read -r target; do
        case "$target" in
            '') continue ;;
            /*|../*|*/../*|*/..|..|.|./*|*/./*) exit 1 ;;
            */) [ -d "$target" ] && [ ! -L "${target%/}" ] || continue ;;
            *) [ -f "$target" ] && [ ! -L "$target" ] || continue ;;
        esac
        git --literal-pathspecs clean -fdX -- "$target"
    done
    if [ -d .tmp ] && [ ! -L .tmp ] && git check-ignore -q -- .tmp/; then
        find .tmp -xdev -mindepth 1 -maxdepth 1 -type f -mtime +0 -ctime +0 \
            -exec git --literal-pathspecs clean -fX -- {} +
    fi
