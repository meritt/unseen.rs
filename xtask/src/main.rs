use std::fmt::{Display, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::{env, fs};

use unseen_test_support::{Sha256, hex, json};

const USAGE: &str = "usage: cargo xtask header --check | wasm | xcframework | dist [<dir>] \
                     | dist --pin <dir> | pin --check [<dir>] | corpus [--check] [<src>] | tables [--check]";

const BINARYEN: &str = "133";
const XCODE: &str = "Xcode 27.2\nBuild version 27B52";

const MACOS: &str = "27.0";

const APPLE_TARGETS: [&str; 2] = ["aarch64-apple-darwin", "x86_64-apple-darwin"];

const CORPUS: [&str; 3] = ["README.md", "text.json", "files.json"];

const CORPUS_PIN: &str = "testdata/textcorpus.sha256";

type Result<T = ()> = std::result::Result<T, String>;

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args.as_slice() {
        ["header", "--check"] => target_dir().and_then(|target| header(&target)),
        ["header"] => Err("include/unseen.h is written by hand; `cargo xtask header --check` checks it".to_owned()),
        ["wasm"] => target_dir().and_then(|target| wasm(&target)).map(drop),
        ["xcframework"] => target_dir().and_then(|target| xcframework(&target)).map(drop),
        ["dist"] => dist(None, false),
        ["dist", dir] if !dir.starts_with('-') => dist(Some(Path::new(dir)), false),
        ["dist", "--pin", dir] => dist(Some(Path::new(dir)), true),
        ["pin", "--check"] => check_pin(None),
        ["pin", "--check", dir] => check_pin(Some(Path::new(dir))),
        ["corpus"] => corpus(false, None),
        ["corpus", "--check"] => corpus(true, None),
        ["corpus", "--check", src] => corpus(true, Some(Path::new(src))),
        ["corpus", src] => corpus(false, Some(Path::new(src))),
        ["tables"] => tables(false),
        ["tables", "--check"] => tables(true),
        _ => Err(USAGE.to_owned()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("xtask: {error}");
            ExitCode::FAILURE
        }
    }
}

fn target_dir() -> Result<PathBuf> {
    let metadata = capture(cargo().args(["metadata", "--no-deps", "--format-version", "1", "--locked"]))?;
    json::parse(&metadata)?
        .get("target_directory")
        .as_str()
        .map(PathBuf::from)
        .ok_or_else(|| "cargo metadata has no target_directory".to_owned())
}

fn header(target: &Path) -> Result {
    let root = root();
    let version = version()?;
    run(cargo().args(["build", "-p", "unseen-ffi", "--locked"]))?;
    let work = target.join("staging/header");
    fresh_dir(&work)?;
    let program = work.join("header");
    let ffi = root.join("crates/unseen-ffi");
    let mut cc = Command::new(env::var_os("CC").unwrap_or_else(|| "cc".into()));
    cc.args(["-std=c11", "-Wall", "-Wextra", "-Werror", "-pedantic"])
        .arg(format!("-DUNSEEN_EXPECTED_VERSION=\"{version}\""))
        .arg("-I")
        .arg(ffi.join("include"))
        .arg(ffi.join("tests/header.c"))
        .arg(target.join("debug/libunseen_ffi.a"))
        .arg("-o")
        .arg(&program);
    if cfg!(target_os = "linux") {
        cc.args(["-lgcc_s", "-lutil", "-lrt", "-lpthread", "-lm", "-ldl", "-lc"]);
    }
    run(&mut cc)?;
    run(&mut Command::new(&program))
}

fn wasm(target: &Path) -> Result<PathBuf> {
    let root = root();
    let version = version()?;
    let pkg = root.join("packages/npm");
    if npm_manifest()?.get("version").as_str() != Some(version.as_str()) {
        return Err(format!("packages/npm/package.json has another version than Cargo.toml {version}"));
    }

    let opt = env::var_os("WASM_OPT").map_or_else(|| PathBuf::from("wasm-opt"), PathBuf::from);
    let found = capture(Command::new(&opt).arg("--version"))?;
    if found != format!("wasm-opt version {BINARYEN}") && !found.starts_with(&format!("wasm-opt version {BINARYEN} ")) {
        return Err(format!("{} is {found}, the package is built with binaryen {BINARYEN}", opt.display()));
    }

    run(cargo().args(["build", "-p", "unseen-ffi", "--release", "--locked", "--target", "wasm32-unknown-unknown"]))?;
    let out = pkg.join("dist");
    fresh_dir(&out)?;
    run(Command::new(&opt)
        .args(["-O3", "--strip-debug", "--strip-producers"])
        .arg(target.join("wasm32-unknown-unknown/release/unseen_ffi.wasm"))
        .arg("-o")
        .arg(out.join("unseen.wasm")))?;
    copy(&pkg.join("package.json"), &out.join("package.json"))?;
    copy(&root.join("LICENSE"), &out.join("LICENSE"))?;
    copy(&root.join("readme.md"), &out.join("readme.md"))?;
    let module = read_text(&pkg.join("unseen.js"))?;
    let mark = "const VERSION = '@VERSION@';";
    if module.matches(mark).count() != 1 {
        return Err(format!("packages/npm/unseen.js must hold `{mark}` once"));
    }
    write(&out.join("unseen.js"), &module.replace(mark, &format!("const VERSION = '{version}';")))?;
    Ok(out)
}

fn xcframework(target_dir: &Path) -> Result<PathBuf> {
    let selected = capture(Command::new("xcodebuild").arg("-version"))?;
    if selected != XCODE {
        return Err(format!("XCFramework requires {XCODE}, selected {selected}. Select it with DEVELOPER_DIR."));
    }
    let root = root();
    header(target_dir)?;
    let mut libraries = Vec::new();
    for target in APPLE_TARGETS {
        run(cargo().env("MACOSX_DEPLOYMENT_TARGET", MACOS).args([
            "build",
            "-p",
            "unseen-ffi",
            "--release",
            "--locked",
            "--target",
            target,
        ]))?;
        libraries.push(target_dir.join(target).join("release/libunseen_ffi.a"));
    }

    let work = target_dir.join("staging/xcframework");
    fresh_dir(&work)?;
    let headers = work.join("include/UnseenFFI");
    let include = root.join("crates/unseen-ffi/include");
    for file in ["unseen.h", "module.modulemap"] {
        copy(&include.join(file), &headers.join(file))?;
    }
    let library = work.join("libunseen_ffi.a");
    run(Command::new("lipo").arg("-create").args(&libraries).arg("-output").arg(&library))?;

    let framework = root.join("packages/swift/UnseenFFI.xcframework");
    if framework.exists() {
        fs::remove_dir_all(&framework).map_err(at(framework.display()))?;
    }
    run(Command::new("xcodebuild")
        .arg("-create-xcframework")
        .arg("-library")
        .arg(&library)
        .arg("-headers")
        .arg(work.join("include"))
        .arg("-output")
        .arg(&framework))?;
    copy(&root.join("LICENSE"), &framework.join("LICENSE"))?;
    Ok(framework)
}

fn dist(dir: Option<&Path>, pin: bool) -> Result {
    let target = target_dir()?;
    let version = version()?;
    let dest = dir_or_default(dir, &version)?;
    if dest.exists() && fs::read_dir(&dest).map_err(at(dest.display()))?.next().is_some() {
        return Err(format!("{} is not empty", dest.display()));
    }

    let out = target.join("staging/release");
    fresh_dir(&out)?;
    let tools = tools(&target)?;
    let module = wasm(&target)?;
    let framework = xcframework(&target)?;

    let base = npm_manifest()?.get("name").as_str().ok_or("packages/npm/package.json has no name")?.to_owned();
    let npm = format!("unseen-v{version}-npm.tgz");
    let xcf = format!("unseen-v{version}-xcframework.zip");
    pack(&target, &module, &out.join(&npm))?;
    zip(&framework, &out.join(&xcf))?;

    check_npm(&target, &out.join(&npm), &base)?;
    check_swift(&target, &out.join(&xcf))?;

    let checksum = capture(Command::new("swift").args(["package", "compute-checksum"]).arg(out.join(&xcf)))?;
    let entries = [
        (npm.clone(), format!("\"product\": \"npm\", \"package\": {}", quote(&base))),
        (
            xcf.clone(),
            format!(
                "\"product\": \"xcframework\", \"module\": \"UnseenFFI\", \"targets\": {APPLE_TARGETS:?}, \
                 \"macos\": \"{MACOS}\", \"header\": \"unseen.h\", \"swiftpm_checksum\": {}",
                quote(&checksum)
            ),
        ),
    ];

    let mut sums = String::new();
    let mut listed = Vec::new();
    for (name, extra) in &entries {
        let data = fs::read(out.join(name)).map_err(at(out.join(name).display()))?;
        let sha = hex(&Sha256::digest(&data));
        writeln!(sums, "{sha}  {name}").map_err(|e| e.to_string())?;
        listed.push(format!(
            "    {{ \"name\": {}, {extra}, \"size\": {}, \"sha256\": \"{sha}\" }}",
            quote(name),
            data.len()
        ));
    }
    write(&out.join("SHA256SUMS"), &sums)?;
    write(&out.join("release-manifest.json"), &manifest(&version, &listed, &tools)?)?;

    let checksum = publish_set(&out, &dest, &version)?;
    if pin {
        swift_pin(&version, &checksum, true)?;
    }
    println!("{}", dest.display());
    Ok(())
}

fn tools(target: &Path) -> Result<[String; 2]> {
    let root = root();
    let package = root.join("packages/npm/package.json");
    let npm = npm_manifest()?;
    let pnpm = npm.get("devEngines").get("packageManager").get("version");
    let pnpm = pnpm.as_str().ok_or("packages/npm/package.json pins no pnpm version")?.to_owned();
    let node = format!("v{}", read_text(&root.join(".nvmrc"))?.trim());
    let staged = target.join("staging/npm");
    fresh_dir(&staged)?;
    copy(&package, &staged.join("package.json"))?;
    for (tool, dir, pinned) in [("node", &root, &node), ("pnpm", &staged, &pnpm)] {
        let found = capture(Command::new(tool).arg("--version").current_dir(dir))?;
        if found != *pinned {
            return Err(format!("{tool} is {found}, the release is built with {pinned}"));
        }
    }
    Ok([node, pnpm])
}

fn publish_set(out: &Path, dest: &Path, version: &str) -> Result<String> {
    let staging = dest.with_file_name(format!(".unseen-dist-{}.tmp", std::process::id()));
    let published = (|| {
        copy(out, &staging)?;
        let checksum = verify_release(&staging, version)?;
        fs::rename(&staging, dest).map_err(at(dest.display()))?;
        Ok(checksum)
    })();
    if published.is_err() {
        let _ = fs::remove_dir_all(staging);
    }
    published
}

fn manifest(version: &str, listed: &[String], [node, pnpm]: &[String; 2]) -> Result<String> {
    let root = root();
    let git = |args: &[&str]| capture(Command::new("git").args(args).current_dir(&root));
    let rustc =
        capture(Command::new(env::var_os("RUSTC").unwrap_or_else(|| "rustc".into())).arg("-V").current_dir(&root))?;
    let dirty = !git(&["status", "--porcelain", "--untracked-files=no"])?.is_empty();
    let manifest = format!(
        "{{\n  \"name\": \"unseen\",\n  \"version\": {},\n  \"commit\": {},\n  \"dirty\": {dirty},\n  \
         \"files\": [\n{}\n  ],\n  \"tools\": {{ \"rustc\": {}, \"binaryen\": \"{BINARYEN}\", \"xcode\": {}, \
         \"node\": {}, \"pnpm\": {} }}\n}}\n",
        quote(version),
        quote(&git(&["rev-parse", "HEAD"])?),
        listed.join(",\n"),
        quote(&rustc),
        quote(XCODE),
        quote(node),
        quote(pnpm),
    );
    Ok(manifest)
}

fn pack(target: &Path, from: &Path, tgz: &Path) -> Result {
    let staged = target.join("staging/npm");
    fresh_dir(&staged)?;
    copy(from, &staged)?;
    let pack = target.join("staging/pack");
    fresh_dir(&pack)?;
    run(Command::new("pnpm").args(["pack", "--pack-destination"]).arg(&pack).current_dir(&staged))?;
    let packed = fs::read_dir(&pack)
        .map_err(at(pack.display()))?
        .collect::<std::io::Result<Vec<_>>>()
        .map_err(at(pack.display()))?;
    let [archive] = packed.as_slice() else {
        return Err("pnpm pack did not produce one archive".to_owned());
    };
    copy(&archive.path(), tgz)
}

fn check_npm(target: &Path, tgz: &Path, name: &str) -> Result {
    let root = root();
    check_members(
        tgz,
        &capture(Command::new("tar").arg("-tzf").arg(tgz))?,
        "package",
        &["LICENSE", "readme.md", "package.json", "unseen.js", "unseen.wasm"],
    )?;
    let consumer = target.join("staging/consumer/npm");
    fresh_dir(&consumer)?;
    write(&consumer.join("package.json"), "{ \"private\": true, \"type\": \"module\" }\n")?;
    run(Command::new("pnpm").args(["add", "--offline", "--ignore-scripts"]).arg(tgz).current_dir(&consumer))?;
    let installed = consumer.join("node_modules").join(name);
    check_copy(&root.join("readme.md"), &installed.join("readme.md"))?;
    check_copy(&root.join("LICENSE"), &installed.join("LICENSE"))?;
    run(Command::new("node").args(["--test", "packages/npm/test/"]).env("UNSEEN_PACKAGE", &consumer).current_dir(&root))
}

fn check_swift(target: &Path, zip: &Path) -> Result {
    let root = root();
    check_members(
        zip,
        &capture(Command::new("unzip").arg("-Z1").arg(zip))?,
        "UnseenFFI.xcframework",
        &[
            "Info.plist",
            "LICENSE",
            "macos-arm64_x86_64/libunseen_ffi.a",
            "macos-arm64_x86_64/Headers/UnseenFFI/module.modulemap",
            "macos-arm64_x86_64/Headers/UnseenFFI/unseen.h",
        ],
    )?;
    let consumer = target.join("staging/consumer/swift");
    fresh_dir(&consumer)?;
    let package = consumer.join("unseen.rs");
    copy(&root.join("Package.swift"), &package.join("Package.swift"))?;
    for item in ["Sources", "Tests"] {
        copy(&root.join("packages/swift").join(item), &package.join("packages/swift").join(item))?;
    }
    run(Command::new("ditto").args(["-x", "-k"]).arg(zip).arg(package.join("packages/swift")))?;
    let framework = package.join("packages/swift/UnseenFFI.xcframework");
    check_copy(&root.join("LICENSE"), &framework.join("LICENSE"))?;
    let slice = framework.join("macos-arm64_x86_64");
    for header in ["unseen.h", "module.modulemap"] {
        check_copy(
            &root.join("crates/unseen-ffi/include").join(header),
            &slice.join("Headers/UnseenFFI").join(header),
        )?;
    }
    let archs = capture(Command::new("lipo").arg("-archs").arg(slice.join("libunseen_ffi.a")))?;
    let mut architectures: Vec<_> = archs.split_whitespace().collect();
    architectures.sort_unstable();
    let plist = capture(
        Command::new("plutil")
            .args(["-extract", "AvailableLibraries", "json", "-o", "-"])
            .arg(framework.join("Info.plist")),
    )?;
    let libraries = json::parse(&plist)?;
    let Some([library]) = libraries.as_array() else {
        return Err("XCFramework must declare one universal macOS library".to_owned());
    };
    let declared = library.get("SupportedArchitectures").as_array().ok_or("XCFramework has no architectures")?;
    let mut declared: Vec<_> = declared.iter().map(json::Value::as_str).collect();
    declared.sort_unstable();
    if architectures != ["arm64", "x86_64"]
        || declared != [Some("arm64"), Some("x86_64")]
        || library.get("LibraryIdentifier").as_str() != Some("macos-arm64_x86_64")
        || library.get("LibraryPath").as_str() != Some("libunseen_ffi.a")
        || library.get("HeadersPath").as_str() != Some("Headers")
        || library.get("SupportedPlatform").as_str() != Some("macos")
    {
        return Err("XCFramework archive or Info.plist differs from its arm64/x86_64 macOS layout".to_owned());
    }
    run(Command::new("swift")
        .arg("test")
        .arg("--package-path")
        .arg(&package)
        .env("UNSEEN_CORPUS", root.join("testdata/textcorpus")))?;

    let app = consumer.join("app");
    write(
        &app.join("Package.swift"),
        "// swift-tools-version: 6.4\n\
         import PackageDescription\n\n\
         let package = Package(\n\
         \x20   name: \"App\",\n\
         \x20   platforms: [.macOS(.v27)],\n\
         \x20   dependencies: [.package(path: \"../unseen.rs\")],\n\
         \x20   targets: [.executableTarget(name: \"App\", dependencies: [.product(name: \"Unseen\", package: \"unseen.rs\")])]\n\
         )\n",
    )?;
    write(
        &app.join("Sources/App/main.swift"),
        "import Unseen\n\nlet output = try Unseen.sanitize(\"a\\u{200B}b\")\nprecondition(output == \"ab\")\n",
    )?;
    run(Command::new("swift").arg("run").arg("--package-path").arg(&app))
}

fn check_members(archive: &Path, listing: &str, prefix: &str, names: &[&str]) -> Result {
    let mut actual: Vec<_> = listing.lines().collect();
    let mut expected: Vec<_> = names.iter().map(|name| format!("{prefix}/{name}")).collect();
    actual.sort_unstable();
    expected.sort_unstable();
    if actual == expected {
        Ok(())
    } else {
        Err(format!("{}: expected {expected:?}, found {actual:?}", archive.display()))
    }
}

fn check_copy(source: &Path, installed: &Path) -> Result {
    if fs::read(source).map_err(at(source.display()))? == fs::read(installed).map_err(at(installed.display()))? {
        Ok(())
    } else {
        Err(format!("{} differs from {}", installed.display(), source.display()))
    }
}

fn check_pin(dir: Option<&Path>) -> Result {
    let version = version()?;
    let dir = dir_or_default(dir, &version)?;
    let checksum = verify_release(&dir, &version)?;
    swift_pin(&version, &checksum, false)
}

fn verify_release(dir: &Path, version: &str) -> Result<String> {
    let npm = format!("unseen-v{version}-npm.tgz");
    let xcf = format!("unseen-v{version}-xcframework.zip");
    let expected_files = [npm.as_str(), xcf.as_str(), "SHA256SUMS", "release-manifest.json"];
    let actual = fs::read_dir(dir).map_err(at(dir.display()))?;
    let mut count = 0;
    for entry in actual {
        let entry = entry.map_err(at(dir.display()))?;
        if !entry.file_type().map_err(at(entry.path().display()))?.is_file()
            || !entry.file_name().to_str().is_some_and(|name| expected_files.contains(&name))
        {
            return Err(format!("unexpected release entry {}", entry.path().display()));
        }
        count += 1;
    }
    if count != expected_files.len() {
        return Err(format!("{} must contain {}", dir.display(), expected_files.join(", ")));
    }
    let text = read_text(&dir.join("release-manifest.json"))?;
    let manifest = json::parse(&text).map_err(at(dir.join("release-manifest.json").display()))?;
    if manifest.get("name").as_str() != Some("unseen") || manifest.get("version").as_str() != Some(version) {
        return Err(format!("{} is not the unseen release of version {version}", dir.display()));
    }
    if !manifest.get("commit").as_str().is_some_and(|id| id.len() == 40 && id.bytes().all(|b| b.is_ascii_hexdigit()))
        || manifest.get("dirty").as_bool().is_none()
        || ["rustc", "binaryen", "node", "pnpm"]
            .iter()
            .any(|tool| manifest.get("tools").get(tool).as_str().is_none_or(str::is_empty))
    {
        return Err("release manifest is missing build provenance".to_owned());
    }
    if manifest.get("tools").get("xcode").as_str() != Some(XCODE) {
        return Err(format!("release manifest must identify {XCODE}"));
    }
    let files = manifest.get("files").as_array().ok_or("release manifest has no files array")?;
    if files.len() != 2 {
        return Err("release manifest must list exactly two archives".to_owned());
    }
    let package = npm_manifest()?;
    let expected_package = package.get("name").as_str().ok_or("npm package has no name")?;
    let mut checksums = Vec::new();
    let mut swift = String::new();
    for (name, product) in [(&npm, "npm"), (&xcf, "xcframework")] {
        let entry = files
            .iter()
            .find(|f| f.get("name").as_str() == Some(name))
            .ok_or_else(|| format!("release manifest is missing {name}"))?;
        let bytes = fs::read(dir.join(name)).map_err(at(dir.join(name).display()))?;
        let sha = hex(&Sha256::digest(&bytes));
        if entry.get("product").as_str() != Some(product)
            || entry.get("sha256").as_str() != Some(&sha)
            || entry.get("size").as_u64() != Some(bytes.len() as u64)
        {
            return Err(format!("{name}: product, size, or SHA-256 differs from the manifest"));
        }
        if product == "npm" {
            if entry.get("package").as_str() != Some(expected_package) {
                return Err(format!("{name}: expected npm package {expected_package}"));
            }
        } else {
            if entry.get("swiftpm_checksum").as_str() != Some(&sha)
                || entry.get("module").as_str() != Some("UnseenFFI")
                || entry.get("macos").as_str() != Some(MACOS)
                || entry.get("header").as_str() != Some("unseen.h")
                || !entry
                    .get("targets")
                    .as_array()
                    .is_some_and(|targets| targets.iter().map(json::Value::as_str).eq(APPLE_TARGETS.map(Some)))
            {
                return Err(format!("{name}: invalid XCFramework entry in release manifest"));
            }
            swift.clone_from(&sha);
        }
        checksums.push(format!("{sha}  {name}"));
    }
    let sums = read_text(&dir.join("SHA256SUMS"))?;
    let mut lines: Vec<_> = sums.lines().collect();
    checksums.sort_unstable();
    lines.sort_unstable();
    if lines != checksums {
        return Err("SHA256SUMS must match both release archives".to_owned());
    }
    Ok(swift)
}

const RELEASE_LINE: &str = "let release: (url: String, checksum: String)? = ";

fn swift_pin(version: &str, checksum: &str, update: bool) -> Result {
    let name = format!("unseen-v{version}-xcframework.zip");
    let repository = workspace_field("repository")?
        .ok_or("Cargo.toml has no workspace repository to name the release by".to_owned())?;
    let value = format!(
        "(url: {}, checksum: {})",
        quote(&format!("{repository}/releases/download/v{version}/{name}")),
        quote(checksum)
    );

    let path = root().join("Package.swift");
    let swift = read_text(&path)?;
    let lines: Vec<&str> = swift.lines().filter(|line| line.starts_with(RELEASE_LINE)).collect();
    let [current] = lines.as_slice() else {
        return Err(format!("Package.swift must hold one line starting `{RELEASE_LINE}`"));
    };
    let wanted = format!("{RELEASE_LINE}{value}");
    if *current == wanted {
        return Ok(());
    }
    if !update {
        return Err(format!("Package.swift does not pin {name} to {checksum}"));
    }
    let temporary = path.with_file_name(format!(".Package.swift.{}.tmp", std::process::id()));
    let mut file = fs::File::create_new(&temporary).map_err(at(temporary.display()))?;
    let written = std::io::Write::write_all(&mut file, swift.replacen(current, &wanted, 1).as_bytes())
        .and_then(|()| fs::rename(&temporary, &path));
    if let Err(error) = written {
        let _ = fs::remove_file(&temporary);
        return Err(format!("{}: {error}", path.display()));
    }
    println!("Package.swift names {name} {checksum}");
    Ok(())
}

fn dir_or_default(dir: Option<&Path>, version: &str) -> Result<PathBuf> {
    match dir {
        Some(dir) => std::path::absolute(dir).map_err(at(dir.display())),
        None => Ok(root().join(format!("dist/v{version}"))),
    }
}

fn corpus(check: bool, src: Option<&Path>) -> Result {
    let root = root();
    let copy_dir = root.join("testdata/textcorpus");
    let pin_path = root.join(CORPUS_PIN);
    let source = src.map_or_else(|| root.join("../s3/testdata/textcorpus"), Path::to_path_buf);
    let git = |args: &[&str]| capture(Command::new("git").args(args).current_dir(&source));

    if !check {
        if !git(&["status", "--porcelain", "--", "."])?.is_empty() {
            return Err(format!("{} has uncommitted changes: pin a committed corpus", source.display()));
        }
        let commit = git(&["log", "-1", "--format=%H", "--", "."])?;
        let mut pin = format!("commit {commit}\n");
        for file in CORPUS {
            let data = fs::read(source.join(file)).map_err(at(source.join(file).display()))?;
            write_bytes(&copy_dir.join(file), &data)?;
            writeln!(pin, "{}  {file}", hex(&Sha256::digest(&data))).map_err(|e| e.to_string())?;
        }
        write(&pin_path, &pin)?;
        println!("testdata/textcorpus is the service's corpus at {commit}");
        return Ok(());
    }

    let pin = read_text(&pin_path)?;
    let mut commit = None;
    let mut pinned = Vec::new();
    for line in pin.lines() {
        if let Some(c) = line.strip_prefix("commit ") {
            commit = Some(c);
        } else if let Some((sha, file)) = line.split_once("  ") {
            pinned.push((file, sha));
        } else {
            return Err(format!("{CORPUS_PIN}: unexpected line {line:?}"));
        }
    }
    let commit = commit.ok_or_else(|| format!("{CORPUS_PIN} names no commit"))?;
    if pinned.iter().map(|(f, _)| *f).ne(CORPUS) {
        return Err(format!("{CORPUS_PIN} must list {}", CORPUS.join(", ")));
    }
    for (file, sha) in &pinned {
        let data = fs::read(copy_dir.join(file)).map_err(at(copy_dir.join(file).display()))?;
        if hex(&Sha256::digest(&data)) != *sha {
            return Err(format!("testdata/textcorpus/{file} differs from {CORPUS_PIN}: run `cargo xtask corpus`"));
        }
    }
    if src.is_none() && !source.is_dir() {
        println!("testdata/textcorpus matches {CORPUS_PIN}; no service checkout to compare with");
        return Ok(());
    }
    for (file, _) in &pinned {
        let original = Command::new("git")
            .args(["show", &format!("{commit}:./{file}")])
            .current_dir(&source)
            .stderr(Stdio::inherit())
            .output()
            .map_err(at("git show"))?;
        if !original.status.success() {
            return Err(format!("{} has no {file} at {commit}", source.display()));
        }
        if fs::read(copy_dir.join(file)).map_err(at(copy_dir.join(file).display()))? != original.stdout {
            return Err(format!("testdata/textcorpus/{file} differs from the service at {commit}"));
        }
    }
    println!("testdata/textcorpus is the service's corpus at {commit}");
    Ok(())
}

fn tables(check: bool) -> Result {
    let mut command = cargo();
    command.args(["run", "-q", "-p", "unseen-tablegen", "--locked", "--offline", "--"]);
    if check {
        command.arg("--check");
    }
    run(&mut command)
}

fn zip(item: &Path, to: &Path) -> Result {
    let parent = item.parent().ok_or_else(|| format!("{} has no parent", item.display()))?;
    let name = item.file_name().ok_or_else(|| format!("{} has no name", item.display()))?;
    let mut entries = Vec::new();
    normalize(item, Path::new(name), &mut entries)?;
    entries.sort();
    let mut list = String::new();
    for entry in &entries {
        let entry = entry.to_str().ok_or_else(|| format!("{} is not UTF-8", entry.display()))?;
        if entry.contains('\n') {
            return Err(format!("{entry:?} cannot be listed for zip"));
        }
        list.push_str(entry);
        list.push('\n');
    }
    if to.exists() {
        fs::remove_file(to).map_err(at(to.display()))?;
    }
    let mut command = Command::new("zip");
    command.args(["-X", "-D", "-q", "-@"]).arg(to).current_dir(parent).env("TZ", "UTC");
    eprintln!("+ {}", show(&command));
    let mut child = command.stdin(Stdio::piped()).spawn().map_err(at("zip"))?;
    let mut stdin = child.stdin.take().ok_or("zip has no stdin")?;
    std::io::Write::write_all(&mut stdin, list.as_bytes()).map_err(at("zip"))?;
    drop(stdin);
    let status = child.wait().map_err(at("zip"))?;
    if status.success() { Ok(()) } else { Err(format!("zip failed: {status}")) }
}

fn normalize(path: &Path, relative: &Path, entries: &mut Vec<PathBuf>) -> Result {
    use std::os::unix::fs::PermissionsExt as _;
    const YEAR_2000: u64 = 946_684_800;
    let meta = fs::symlink_metadata(path).map_err(at(path.display()))?;
    if meta.is_dir() {
        for entry in fs::read_dir(path).map_err(at(path.display()))? {
            let entry = entry.map_err(at(path.display()))?;
            normalize(&entry.path(), &relative.join(entry.file_name()), entries)?;
        }
        return Ok(());
    }
    if !meta.is_file() {
        return Err(format!("{} is neither a file nor a directory", path.display()));
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o644)).map_err(at(path.display()))?;
    fs::File::options()
        .write(true)
        .open(path)
        .and_then(|f| f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(YEAR_2000)))
        .map_err(at(path.display()))?;
    entries.push(relative.to_path_buf());
    Ok(())
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("xtask sits in the workspace root").to_path_buf()
}

fn version() -> Result<String> {
    workspace_field("version")?.ok_or_else(|| "Cargo.toml has no workspace version".to_owned())
}

fn npm_manifest() -> Result<json::Value> {
    let path = root().join("packages/npm/package.json");
    json::parse(&read_text(&path)?).map_err(at(path.display()))
}

fn workspace_field(key: &str) -> Result<Option<String>> {
    let manifest = read_text(&root().join("Cargo.toml"))?;
    let section = manifest
        .split_once("[workspace.package]\n")
        .map(|(_, rest)| rest.split("\n[").next().unwrap_or_default())
        .ok_or("Cargo.toml has no [workspace.package]")?;
    Ok(section.lines().find_map(|line| {
        let value = line.strip_prefix(key)?.trim_start().strip_prefix('=')?.trim();
        value.strip_prefix('"')?.strip_suffix('"').map(str::to_owned)
    }))
}

fn cargo() -> Command {
    let mut command = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    command.current_dir(root());
    command
}

fn run(command: &mut Command) -> Result {
    eprintln!("+ {}", show(command));
    let status = command.status().map_err(at(show(command)))?;
    if status.success() { Ok(()) } else { Err(format!("{} failed: {status}", show(command))) }
}

fn capture(command: &mut Command) -> Result<String> {
    let output = command.stderr(Stdio::inherit()).output().map_err(at(show(command)))?;
    if !output.status.success() {
        return Err(format!("{} failed: {}", show(command), output.status));
    }
    String::from_utf8(output.stdout).map(|s| s.trim().to_owned()).map_err(at(show(command)))
}

fn show(command: &Command) -> String {
    let mut words = vec![command.get_program().to_string_lossy()];
    words.extend(command.get_args().map(|arg| arg.to_string_lossy()));
    words.join(" ")
}

fn quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if u32::from(c) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn fresh_dir(path: &Path) -> Result {
    if path.exists() {
        fs::remove_dir_all(path).map_err(at(path.display()))?;
    }
    fs::create_dir_all(path).map_err(at(path.display()))
}

fn copy(from: &Path, to: &Path) -> Result {
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent).map_err(at(parent.display()))?;
    }
    if from.is_dir() {
        fs::create_dir_all(to).map_err(at(to.display()))?;
        for entry in fs::read_dir(from).map_err(at(from.display()))? {
            let entry = entry.map_err(at(from.display()))?;
            copy(&entry.path(), &to.join(entry.file_name()))?;
        }
        Ok(())
    } else {
        fs::copy(from, to).map(drop).map_err(at(from.display()))
    }
}

fn read_text(path: &Path) -> Result<String> {
    fs::read_to_string(path).map_err(at(path.display()))
}

fn write(path: &Path, text: &str) -> Result {
    write_bytes(path, text.as_bytes())
}

fn write_bytes(path: &Path, data: &[u8]) -> Result {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(at(parent.display()))?;
    }
    fs::write(path, data).map_err(at(path.display()))
}

fn at<E: Display>(what: impl Display) -> impl FnOnce(E) -> String {
    let what = what.to_string();
    move |error| format!("{what}: {error}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_set_checks_both_archives_and_their_inventory() {
        let work = env::temp_dir().join(format!("unseen-release-check-{}", std::process::id()));
        let dir = work.join("input");
        fs::create_dir_all(&dir).unwrap();
        let version = "0.2.0";
        let npm = "unseen-v0.2.0-npm.tgz";
        let xcf = "unseen-v0.2.0-xcframework.zip";
        fs::write(dir.join(npm), b"npm").unwrap();
        fs::write(dir.join(xcf), b"zip").unwrap();
        let npm_sha = hex(&Sha256::digest(b"npm"));
        let zip_sha = hex(&Sha256::digest(b"zip"));
        let manifest = format!(
            r#"{{
            "name":"unseen","version":"0.2.0","commit":"{commit}","dirty":true,
            "tools":{{"rustc":"r","binaryen":"b","xcode":{xcode},"node":"n","pnpm":"p"}},
            "files":[
                {{"name":"{npm}","product":"npm","package":"@meritt/unseen-wasm","size":3,"sha256":"{npm_sha}"}},
                {{"name":"{xcf}","product":"xcframework","module":"UnseenFFI","targets":{APPLE_TARGETS:?},
                "macos":"{MACOS}","header":"unseen.h","swiftpm_checksum":"{zip_sha}","size":3,"sha256":"{zip_sha}"}}
            ]}}"#,
            commit = "0".repeat(40),
            xcode = quote(XCODE)
        );
        let sums = format!("{npm_sha}  {npm}\n{zip_sha}  {xcf}\n");
        fs::write(dir.join("release-manifest.json"), &manifest).unwrap();
        fs::write(dir.join("SHA256SUMS"), &sums).unwrap();
        assert_eq!(verify_release(&dir, version).unwrap(), zip_sha);
        fs::write(dir.join("release-manifest.json"), manifest.replace(&quote(XCODE), "\"Xcode 27.2\"")).unwrap();
        assert!(verify_release(&dir, version).is_err());
        fs::write(dir.join("release-manifest.json"), &manifest).unwrap();

        fs::write(dir.join(npm), b"new").unwrap();
        let destination = work.join("published");
        assert!(publish_set(&dir, &destination, version).is_err());
        assert!(!destination.exists());
        fs::write(dir.join(npm), b"npm").unwrap();
        fs::write(dir.join(xcf), b"bad").unwrap();
        assert!(verify_release(&dir, version).is_err());
        fs::write(dir.join(xcf), b"zip").unwrap();
        fs::write(dir.join("SHA256SUMS"), format!("{sums}{npm_sha}  {npm}\n")).unwrap();
        assert!(verify_release(&dir, version).is_err());
        fs::write(dir.join("SHA256SUMS"), &sums).unwrap();
        fs::write(dir.join("release-manifest.json"), manifest.replace("\"size\":3", "\"size\":4")).unwrap();
        assert!(verify_release(&dir, version).is_err());
        fs::write(dir.join("release-manifest.json"), manifest).unwrap();

        fs::create_dir(&destination).unwrap();
        assert_eq!(publish_set(&dir, &destination, version).unwrap(), zip_sha);
        assert_eq!(verify_release(&destination, version).unwrap(), zip_sha);
        fs::write(destination.join("extra"), []).unwrap();
        assert!(verify_release(&destination, version).is_err());
        fs::remove_dir_all(work).unwrap();
    }
}
