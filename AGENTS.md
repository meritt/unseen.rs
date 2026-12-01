# AGENTS.md

Rust core behind a C ABI, shipped as a crate, a WebAssembly npm package and a Swift package. Design: [docs/architecture.md](docs/architecture.md).

## Layout

| Path | Contents |
|---|---|
| `crates/unseen-core` | public Rust API; no dependencies, no `unsafe` |
| `crates/unseen-ffi` | C ABI; `include/unseen.h` is hand-written |
| `crates/unseen-tablegen` | generates `unseen-core/src/unicode17_data.rs` from pinned UCD files |
| `crates/unseen-test-support` | SHA-256 and JSON for tools and tests |
| `xtask` | build, checks, release set |
| `packages/npm`, `packages/swift` | bindings; the Swift manifest is `Package.swift` at the root |
| `testdata/textcorpus` | reference corpus, pinned by `testdata/textcorpus.sha256`; never edited by hand |

## Toolchain

Build with rustup using the Rust pinned in `rust-toolchain.toml`, Node.js from `.nvmrc`, pnpm from `packages/npm/package.json` and Binaryen 133 (`WASM_OPT` overrides the path). `cargo xtask dist` refuses other Node.js, pnpm, Binaryen and Xcode versions. Swift distribution requires Xcode 27.2 (build 27B52). Select the matching installation with `DEVELOPER_DIR` when several are installed. The deployment target is macOS 27. The published Rust core supports Rust 1.100.0 and newer.

## Checks

```bash
cargo fmt --all --check
CARGO_BUILD_WARNINGS=deny cargo clippy --workspace --all-targets --locked
CARGO_BUILD_WARNINGS=deny cargo clippy -p unseen-core -p unseen-ffi --locked --target wasm32-unknown-unknown
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked
cargo +1.100.0 check --locked -p unseen-core --lib
cargo test --workspace --locked
cargo xtask header --check
cargo xtask tables --check
cargo xtask corpus --check
cargo deny --locked check
cargo +nightly-2026-12-01 miri test -p unseen-ffi --locked
cargo package -p unseen-core --locked
cargo xtask dist <empty-dir>
cargo xtask pin --check <dir>
```

PR and main CI run these checks. Table checks read the pinned Unicode 17 archive from the repository and need no network.

## Rules

- No external crates.
- `include/unseen.h`, `unseen-ffi` and the wasm32 offsets in `packages/npm/unseen.js` change together.
- The macOS floor changes together in `Package.swift` and `MACOS` in `xtask`.
- Corpus update: `cargo xtask corpus <upstream testdata/textcorpus>`. A corpus failure is a defect in this code.
- Unicode update: change `UNICODE_VERSION` and the source pins in `unseen-tablegen` and the version in `unseen_unicode_version`, pack the 12 files listed by `cargo run -p unseen-tablegen -- --urls` into `crates/unseen-tablegen/data/unicode-<UNICODE_VERSION>.zip` under their base names, then `cargo xtask tables`.
- Commit messages: one Russian line, present-tense verb.

## Release

1. In the feature branch, change the workspace and npm versions, `expectedVersion` in `Unseen.swift` and the Swift example in `readme.md`, update `Cargo.lock`, then run the following commands using a new directory for this candidate. The first command tests the npm tarball and XCFramework ZIP as a consumer, then records the tested ZIP's SHA-256 and URL in `Package.swift`.

   ```bash
   cargo xtask dist --pin /tmp/unseen-candidate
   cargo xtask pin --check /tmp/unseen-candidate
   ```

2. Run the site's browser acceptance with this tarball. Record the npm SHA-256 from `SHA256SUMS` with the results. Merge the version, source changes and Swift pin together.
3. Wait for successful **push CI on main** for the exact merge commit. Download its `release-set` into a fresh directory. Check the manifest commit against main, verify the Swift pin and compare both candidate archive digests. If bytes differ, investigate the build inputs and repeat browser acceptance on the canonical tarball before tagging.

   ```bash
   gh run download <main-push-run-id> --repo meritt/unseen.rs --name release-set --dir /tmp/unseen-main
   cargo xtask pin --check /tmp/unseen-main
   diff /tmp/unseen-candidate/SHA256SUMS /tmp/unseen-main/SHA256SUMS
   ```

4. Create and push the annotated tag for that commit. Release takes the four files from the successful push CI for that SHA, reads the uploaded assets back, verifies the immutable release and delivers the same tarball to GitHub Packages.

   ```bash
   git tag -a vX.Y.Z <verified-main-sha> -m "vX.Y.Z"
   git push origin vX.Y.Z
   ```

5. Once Release succeeds, the owner publishes the verified asset to npmjs and the tagged core to crates.io from a clean checkout.

   ```bash
   gh release download vX.Y.Z --repo meritt/unseen.rs --pattern unseen-vX.Y.Z-npm.tgz --dir /tmp/unseen-npm
   gh release verify-asset vX.Y.Z /tmp/unseen-npm/unseen-vX.Y.Z-npm.tgz --repo meritt/unseen.rs
   pnpm publish /tmp/unseen-npm/unseen-vX.Y.Z-npm.tgz --access public --registry https://registry.npmjs.org
   git checkout --detach vX.Y.Z
   cargo publish -p unseen-core --locked
   ```

Enable immutable releases in repository settings. GitHub Packages must grant this repository Actions access to the package. The Release workflow uses the job-scoped `GITHUB_TOKEN` for release and package writes. The owner uses credentials with publication rights for `@meritt/unseen-wasm` and `unseen-core` in their local registry credential stores. Keep those credentials out of the repository and CI.

### Recovery

| Failure | Action |
|---|---|
| CI run or artifact missing | Wait for, or rerun, the main push CI for the same SHA. Resume Release once that run is green and its artifact is available. |
| Hashes, manifest, tag target or Swift pin differ | Stop before publication. Fix the candidate in the feature branch, merge and repeat the checks for the resulting main commit. |
| Draft, readback or publish interrupted | Rerun the failed job. Release resumes the draft, compares every asset, and reuses an already published matching release. If a draft contains extra assets, inspect and correct the draft first. |
| Immutable-release or GitHub Packages verification interrupted | Rerun the failed job. Delivery accepts an existing registry version only when its SHA-512 integrity matches the attested tarball. Resolve credential failures before retrying. |
| Published release or registry version has incorrect bytes | Publish a new patch version. |
