# Architecture

## Scope

Unseen cleans UTF-8 according to its Unicode 17 policy. It powers the hidden-character inspector on the simonenko site. `sanitize_text` accepts bytes and returns owned UTF-8 or a refusal code. `sanitize_text_report` also returns the edit list and complete totals. `sanitize_file` identifies a named file and cleans supported text. Binary files return their detected MIME type and extension.

## Components

```text
unseen-tablegen ──► unicode17_data.rs
                          │
                     unseen-core          pure functions; no I/O, no unsafe, no dependencies
                          │
                     unseen-ffi           C ABI; the only unsafe code
                ┌─────────┴──────────┐
     unseen.wasm + unseen.js    UnseenFFI.xcframework + Unseen (Swift)
```

The core owns text policy. Bindings marshal arguments, translate offsets and status codes, and release the buffers they receive.

## Pipeline

```text
text:  bytes ─► policy ─► normalize ─► verify ─► UTF-8
                 │          │            │
                 │          │            └─ independent rescan of the output
                 │          └─ homoglyphs, trailing whitespace, line breaks → LF
                 └─ per-scalar keep / remove / reject from Unicode 17 tables

file:  name, bytes ─► extension gate ─► content sniff ─► text subtype ─► text
                                              └─► Binary { mime, ext }
```

| Stage | Removes | Rejects |
|---|---|---|
| policy | BOM, format and bidi controls, tags, private use, noncharacters, unassigned; joiners and variation selectors outside registered emoji sequences; marks without a base | NUL, controls, invalid UTF-8, more than 32 combining marks |
| normalize | horizontal whitespace before a line end or the end of text; CR of CRLF | — |

Normalization replaces a Latin, Cyrillic, Greek, Armenian or Cherokee letter with its look-alike from the script that holds a strict majority of letters in its word. In a host name, look-alikes become Latin unless one of them belongs to the TLD's script. CR, VT, NEL, LS and PS become LF.

The normalizer borrows contiguous words and pending whitespace from the input. It joins spans in a buffer when a removal splits a word. The first normalizer drops its working buffers before verification. The verifier normalizes the output again, compares each emitted chunk against the candidate bytes and checks that it consumed the whole result.

The report records ordered, non-overlapping edits during the first pass. Applying a complete list to the input yields the output. When the list reaches its cap, the engine keeps computing the entire output and the per-reason span and byte totals. A localized policy refusal includes the first rejected run and the reason for its first scalar.

## Bounds

| Limit | Value | On excess |
|---|---|---|
| `MAX_INPUT_BYTES` | 100 MiB, input and output | `too_large` |
| `MAX_WORK` | 16 × `MAX_INPUT_BYTES` work units per policy pass | `too_complex` |
| `MAX_NORMALIZE_WORK` | 64 × `MAX_INPUT_BYTES` work units per normalization pass | `too_complex` |
| `MAX_EDITS` | 100 000 report fragments | `truncated`; totals stay complete |

The engine polls for cancellation before examining a file name or signature and throughout text processing. The simonenko page limits input separately to 100,000 UTF-16 units and runs each scan in a worker.

On one 100 MiB ASCII word, the largest native process RSS across three fresh runs fell from 406.03 MiB in 0.1.0 to 201.83 MiB in 0.2.0. Wasm linear memory after the first report fell from 585.88 MiB to 201.44 MiB. Both versions started with 1.25 MiB. On 100 MiB of mixed-script prose both used about 202 MiB of native RSS and 201 MiB of Wasm memory. The long-word native report took 1.53 s and 2.28 s respectively (medians, with other builds running). These measurements used Rust 1.100.1 in release mode, Binaryen 133 and Node 26.13.1. RSS includes the input and output. Wasm linear memory excludes the JS heap. The final package's JS and Wasm together occupy 81,795 bytes when separately gzipped at level 9.

## C ABI

- The caller provides an `unseen_result` or `unseen_report`. The library fills it and returns its status.
- A byte pointer may be NULL only with length 0; `cancel` may be NULL.
- Buffers belong to the library until `unseen_result_free` or `unseen_report_free`; freeing twice is a no-op.
- Calls are reentrant and thread-safe. Cancellation is an `unseen_cancel_fn` with a context pointer.
- A panic never crosses the boundary. Native builds return `UNSEEN_INTERNAL`; in wasm32 a panic traps the instance.
- `unseen_version` identifies the build. Bindings refuse a library whose version differs from their own.

## Bindings

**WebAssembly.** The package ships independent `unseen.js` and `unseen.wasm` files. The site's worker calls `await load(compiledModule)` without a network request, verifies `engine.version` against the page's pin, then calls the synchronous `scan(input)`. Success returns `{output, edits, truncated, totals}`. Refusals throw an error with a string `code` and an optional `at`. Half-open ranges refer to the original input, in UTF-16 units for strings and bytes for buffer views. The JS facade honors the view's offset and length. The Rust FFI asserts the wasm32 layout at compile time. The facade checks the version before reading report structures and frees returned buffers after copying them. A domain refusal leaves the instance usable. A Wasm trap yields `internal` and retires the instance immediately. The next request can use a fresh instance from the saved compiled module.

**Swift.** `UnseenFFI.xcframework` holds one universal static library for `arm64` and `x86_64` with the header as module `UnseenFFI` under `Headers/UnseenFFI/`, which keeps its module map distinct from other Rust libraries in the same app. `Package.swift` uses a local build when present, otherwise the release binary pinned by URL and checksum. `Unseen` calls synchronously and passes `Task.isCancelled` as the cancellation poll.

## Conformance

`testdata/textcorpus` is pinned to S3 revision `b9d26c11812993f4237f68b2ea6940b1cd3cf374`. Rust checks output bytes, file classification, randomized cases and work counts. The npm consumer exercises the public text report. Rust and Swift cover file classification, and a compiled C consumer checks the header against the library. The upstream case `work budget exhausted` expects `malformed` in S3. Unseen asserts that upstream expectation and exposes `too_complex` for the same input.

`unseen-core` compiles the checked-in generated tables. `cargo xtask tables --check` independently regenerates them from 12 SHA-256-pinned Unicode sources and compares the bytes. The sources are committed as one archive in `crates/unseen-tablegen/data`.

## Distribution

| Artifact | Consumer |
|---|---|
| `unseen-core` crate | crates.io |
| `unseen-vX.Y.Z-npm.tgz`, package `@meritt/unseen-wasm` | GitHub Packages, npmjs.com and the site's vendor step |
| `unseen-vX.Y.Z-xcframework.zip` | SwiftPM, through `Package.swift` |

`cargo xtask dist --pin <dir>` builds both archives, tests a consumer installed from each, and pins the tested Swift ZIP in `Package.swift` alongside the version change. The main-branch build verifies the pin again and stores its two archives, manifest and checksums. The annotated tag selects the successful push run of that exact commit. The release workflow verifies and publishes those bytes, then delivers the verified tarball to GitHub Packages. The owner publishes the same tarball to npmjs and the tagged crate to crates.io. The site updates the exact npm pin, lockfile, page and vendored assets together. [Release and recovery](../AGENTS.md#release)
