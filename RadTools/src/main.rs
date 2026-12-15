//! Cross-platform developer and release tooling for RadByte.
mod audit;
mod bench;
mod oracle;
mod provenance;
mod radon;
mod release;
mod version_package;

use std::path::PathBuf;

use rad_core::app::launcher::{LauncherKind, format_version_line, parse_launcher_cli_args};

fn usage() -> &'static str {
    "Usage: rad-tools stage-release <target> [build-directory] [output-directory]\n\
     rad-tools release-notes <repository> <tag> [assets-directory] [output-file]\n\
     rad-tools sha256sums <assets-directory> [out-file]\n\
     rad-tools release keygen\n\
     rad-tools release sign --key-env <ENV_VAR> <manifest> <sig-out>\n\
     rad-tools release verify (--public-key <hex32>|--key-env <ENV_VAR>) <manifest> <sig>\n\
     rad-tools package-version <data-directory> <library-file> <versions-directory>\n\
     rad-tools audit-provenance [project-directory]\n\
     rad-tools audit unsafe-baseline [--root <dir>] [--baseline <file>] [--update] [root-directory]\n\
     rad-tools audit size-baseline <dir> [--baseline <file>]\n\
     rad-tools radon keygen <signer-id>\n\
     rad-tools radon pack <payload> --id <id> --version <v> --kind wasm|native --target-os <os> --target-arch <arch> [--signer-key-id <id> --key-hex|--key-file <key>] [--out <file.radon>]\n\
     rad-tools radon sign <file.radon> --signer-key-id <id> (--key-hex|--key-file <key>)\n\
     rad-tools radon verify <file.radon> [--trusted-key <id:hex> ...]\n\
     rad-tools oracle-worldgen --world-dir <path> --seed <i64> --package <version_pkg_dir> [--radius <i32>] [--datapack <jar-or-dir>] [--biome-parameters <report.json>] [--data-driven-features]\n\
     rad-tools bench loadbot --target <host:port> [--bots N] [--duration secs] [--mode idle|walk] [--measure-start] [--start-timeout-secs secs] [--server-pid pid] [--out file.json] [--username-prefix LB] [--proxy-restart-hint]\n\
     rad-tools convert-reports <reports-directory> <data-output-directory>"
}

fn main() {
    if let Err(error) = run() {
        eprintln!("rad-tools: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let cli = parse_launcher_cli_args(args.iter().cloned());
    if cli.version {
        println!(
            "{}",
            format_version_line(LauncherKind::Tools, env!("CARGO_PKG_VERSION"))
        );
        return Ok(());
    }
    if cli.help {
        println!("{}", usage());
        return Ok(());
    }
    let command = args
        .first()
        .and_then(|s| s.to_str())
        .ok_or_else(|| usage().to_string())?;
    match command {
        "stage-release" if (2..=4).contains(&args.len()) => {
            let target = args[1].to_str().ok_or("Target must be UTF-8")?;
            let build = args
                .get(2)
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("target").join(target).join("release"));
            let out = args
                .get(3)
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("release-assets"));
            release::stage(target, &build, &out)
        }
        "sha256sums" if (2..=3).contains(&args.len()) => {
            let assets = PathBuf::from(&args[1]);
            let out = args
                .get(2)
                .map(PathBuf::from)
                .unwrap_or_else(|| assets.join("SHA256S"));
            release::write_sha256sums(&assets, &out)
        }
        "release-notes" if (3..=5).contains(&args.len()) => {
            let repo = args[1].to_str().ok_or("Repository must be UTF-8")?;
            let tag = args[2].to_str().ok_or("Tag must be UTF-8")?;
            let assets = args
                .get(3)
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("release-assets"));
            let output = args
                .get(4)
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("release-notes.md"));
            release::notes(repo, tag, &assets, &output)
        }
        "package-version" if args.len() == 4 => version_package::create(
            &PathBuf::from(&args[1]),
            &PathBuf::from(&args[2]),
            &PathBuf::from(&args[3]),
        ),
        "audit" if args.len() >= 2 => match args[1].to_str() {
            Some("unsafe-baseline") => audit::unsafe_baseline_command(&args[2..]),
            Some("size-baseline") => audit::size_baseline_command(&args[2..]),
            _ => Err(usage().into()),
        },
        "audit-provenance" if args.len() <= 2 => {
            let root = args
                .get(1)
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("."));
            provenance::audit(&root)
        }
        "release" if args.len() >= 2 => match args[1].to_str() {
            Some("keygen") => release::release_keygen(&args[2..]),
            Some("sign") => release::release_sign(&args[2..]),
            Some("verify") => release::release_verify(&args[2..]),
            _ => Err(usage().into()),
        },
        "radon" if args.len() >= 2 => match args[1].to_str() {
            Some("keygen") => radon::keygen(&args[2..]),
            Some("pack") => radon::pack(&args[2..]),
            Some("sign") => radon::sign(&args[2..]),
            Some("verify") => radon::verify(&args[2..]),
            _ => Err(usage().into()),
        },
        "bench" if args.len() >= 2 && args[1].to_str() == Some("loadbot") => {
            bench::command(&args[2..])
        }
        "oracle-worldgen" => oracle::command(&args[1..]),
        "convert-reports" if args.len() == 3 => rad_core::version_package::convert_mojang_reports(
            &PathBuf::from(&args[1]),
            &PathBuf::from(&args[2]),
        ),
        _ => Err(usage().into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_lists_every_supported_command() {
        let usage = usage();
        for command in [
            "stage-release",
            "release keygen",
            "release sign --key-env",
            "release verify (--public-key",
            "release-notes",
            "package-version",
            "audit-provenance",
            "audit unsafe-baseline",
            "audit size-baseline",
            "oracle-worldgen",
            "bench loadbot",
            "convert-reports",
        ] {
            assert!(usage.contains(command), "missing {command}");
        }
        assert!(usage.starts_with("Usage: rad-tools"));
    }
}
