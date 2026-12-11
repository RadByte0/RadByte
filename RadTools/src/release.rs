use std::path::Path;

struct TargetInfo {
    triple: &'static str,
    exe: &'static str,
    library: &'static str,
    ext: &'static str,
    label: &'static str,
}

const TARGETS: [TargetInfo; 8] = [
    TargetInfo {
        triple: "x86_64-pc-windows-msvc",
        exe: ".exe",
        library: "rad_version_26_3",
        ext: ".dll",
        label: "Windows x64 (MSVC)",
    },
    TargetInfo {
        triple: "aarch64-pc-windows-msvc",
        exe: ".exe",
        library: "rad_version_26_3",
        ext: ".dll",
        label: "Windows ARM64 (MSVC)",
    },
    TargetInfo {
        triple: "x86_64-unknown-linux-gnu",
        exe: "",
        library: "librad_version_26_3",
        ext: ".so",
        label: "Linux x64",
    },
    TargetInfo {
        triple: "aarch64-unknown-linux-gnu",
        exe: "",
        library: "librad_version_26_3",
        ext: ".so",
        label: "Linux ARM64",
    },
    TargetInfo {
        triple: "x86_64-unknown-linux-musl",
        exe: "",
        library: "librad_version_26_3",
        ext: ".so",
        label: "Linux x64 (musl)",
    },
    TargetInfo {
        triple: "aarch64-unknown-linux-musl",
        exe: "",
        library: "librad_version_26_3",
        ext: ".so",
        label: "Linux ARM64 (musl)",
    },
    TargetInfo {
        triple: "x86_64-apple-darwin",
        exe: "",
        library: "librad_version_26_3",
        ext: ".dylib",
        label: "macOS x64",
    },
    TargetInfo {
        triple: "aarch64-apple-darwin",
        exe: "",
        library: "librad_version_26_3",
        ext: ".dylib",
        label: "macOS ARM64",
    },
];

pub fn stage(target: &str, build: &Path, out: &Path) -> Result<(), String> {
    let info = TARGETS
        .iter()
        .find(|t| t.triple == target)
        .ok_or("Unsupported release target")?;
    let exe = info.exe;
    let library = info.library;
    let ext = info.ext;
    let mut files: Vec<(String, String)> = ["server", "proxy", "limbo"]
        .iter()
        .map(|service| {
            (
                format!("rad-{service}{exe}"),
                format!("rad-{service}-{target}{exe}"),
            )
        })
        .collect();
    files.push((
        format!("{library}{ext}"),
        format!("rad-version-26.3-{target}{ext}"),
    ));
    let api_lib = if library.starts_with("lib") {
        "librad_api"
    } else {
        "rad_api"
    };
    files.push((
        format!("{api_lib}{ext}"),
        format!("rad-api-v1-{target}{ext}"),
    ));
    for (src, _) in &files {
        if !build.join(src).is_file() {
            return Err(format!(
                "Missing build output: {}",
                build.join(src).display()
            ));
        }
    }
    std::fs::create_dir_all(out).map_err(|e| e.to_string())?;
    for (src, dst) in files {
        std::fs::copy(build.join(src), out.join(dst)).map_err(|e| e.to_string())?;
    }
    // Binary distributions must carry the project's license and notice files.
    for name in [
        "LICENSE-MIT",
        "LICENSE-APACHE",
        "NOTICE",
        "THIRD_PARTY_NOTICES.md",
    ] {
        let source = std::path::Path::new(name);
        if source.is_file() {
            std::fs::copy(source, out.join(name)).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

pub fn notes(repository: &str, tag: &str, assets: &Path, output: &Path) -> Result<(), String> {
    if !repository
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
        || !tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Err("Invalid repository or tag".into());
    }
    let base = format!("https://github.com/{repository}/releases/download/{tag}");
    let mut text = String::from(
        "Download the three launchers for your operating system and architecture.\nRadServer requires compatible, locally supplied version data; see the repository README.\n\n",
    );
    for (title, service) in [
        ("RadServer", "server"),
        ("RadProxy", "proxy"),
        ("RadLimbo", "limbo"),
    ] {
        text.push_str(&format!("<details>\n<summary>{title}</summary>\n\n"));
        for info in &TARGETS {
            let file = format!("rad-{service}-{}{}", info.triple, info.exe);
            if !assets.join(&file).is_file() {
                return Err(format!("Missing release asset: {file}"));
            }
            text.push_str(&format!(
                "- **{}:** [Download]({base}/{file})\n",
                info.label
            ));
        }
        text.push_str("\n</details>\n\n");
    }
    std::fs::write(output, text).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_validates_target_and_copies_expected_artifacts() {
        let dir = std::env::temp_dir().join(format!(
            "radtools_stage_test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let build = dir.join("build");
        let out = dir.join("out");
        std::fs::create_dir_all(&build).unwrap();

        assert!(stage("unknown-target", &build, &out).is_err());
        assert!(stage("x86_64-pc-windows-msvc", &build, &out).is_err());

        for f in [
            "rad-server.exe",
            "rad-proxy.exe",
            "rad-limbo.exe",
            "rad_version_26_3.dll",
            "rad_api.dll",
        ] {
            std::fs::write(build.join(f), b"bin").unwrap();
        }
        stage("x86_64-pc-windows-msvc", &build, &out).unwrap();
        assert!(out.join("rad-server-x86_64-pc-windows-msvc.exe").is_file());
        assert!(
            out.join("rad-version-26.3-x86_64-pc-windows-msvc.dll")
                .is_file()
        );
        assert!(out.join("rad-api-v1-x86_64-pc-windows-msvc.dll").is_file());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn notes_rejects_invalid_inputs_and_renders_when_assets_present() {
        let dir = std::env::temp_dir().join(format!(
            "radtools_notes_test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let assets = dir.join("assets");
        let out = dir.join("notes.md");
        std::fs::create_dir_all(&assets).unwrap();

        assert!(notes("bad repo!", "v0.6.2", &assets, &out).is_err());
        assert!(notes("RadByte0/RadByte", "v0.6.2", &assets, &out).is_err());

        for info in &TARGETS {
            for svc in ["server", "proxy", "limbo"] {
                let name = format!("rad-{svc}-{}{}", info.triple, info.exe);
                std::fs::write(assets.join(name), b"ok").unwrap();
            }
        }
        notes("RadByte0/RadByte", "v0.6.2", &assets, &out).unwrap();
        let rendered = std::fs::read_to_string(&out).unwrap();
        assert!(rendered.contains("RadServer"));
        assert!(rendered.contains("rad-proxy-x86_64-unknown-linux-gnu"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
