//! Internal maintainer & target-authoring CLI for the Yuai ecosystem.
//! Not part of the public user-facing `yuai` CLI; build with:
//! `cargo run --features internal-tools --bin yuai-internal -- <subcommand>`

use clap::{Parser, Subcommand};
use std::fs;
use std::path::{Path, PathBuf};
use yuai::conformance;
use yuai::highlight;
use yuai::{compile_file, compile_file_with_ports, Bundle};

#[derive(Parser)]
#[command(
    name = "yuai-internal",
    version,
    about = "Internal Yuai maintainer tools (conformance, driver codegen, manifest export, bytecode inspection)"
)]
struct InternalCli {
    #[command(subcommand)]
    command: InternalCommands,
}

#[derive(Subcommand)]
enum InternalCommands {
    /// Audit manifest-to-driver conformance for a `.port.yuai`/`.pack.yuai`/`.port.json` and driver source(s)
    Conformance {
        /// Path to `.port.yuai`, `.pack.yuai`, `.port.json`, or `.pack.json` manifest
        manifest: PathBuf,
        /// One or more target driver source files to audit
        #[arg(required = true)]
        drivers: Vec<PathBuf>,
        /// Emit machine-readable JSON instead of human-readable text
        #[arg(long)]
        json: bool,
        /// Minimum component coverage percentage required (exits non-zero if below)
        #[arg(long, default_value_t = 0.0)]
        min_coverage: f64,
        /// Exit non-zero if any anti-patterns are detected or coverage is below --min-coverage
        #[arg(long)]
        strict: bool,
    },
    /// Generate a typed manifest tag registry / driver scaffold from a `.port.yuai`/`.pack.yuai`/`.port.json`
    GenDriver {
        /// Path to `.port.yuai`, `.pack.yuai`, `.port.json`, or `.pack.json` manifest
        manifest: PathBuf,
        /// Target driver language (swift, kotlin, rust, csharp, js)
        #[arg(short, long)]
        lang: String,
        /// Optional output file (defaults to stdout)
        #[arg(short, long)]
        out: Option<PathBuf>,
    },
    /// Export any `.yuai` file (`.port.yuai`, `.pack.yuai`, module, app) or `.ybc` bundle to JSON
    ToJson {
        /// Path to `.yuai` source file or `.ybc` bundle
        input: PathBuf,
        /// Optional output file (defaults to stdout)
        #[arg(short, long)]
        out: Option<PathBuf>,
        /// External port/pack manifest files
        #[arg(short = 'p', long = "port-manifest")]
        port_manifests: Vec<PathBuf>,
        /// Emit only the first `PortDef` object instead of the full `Bundle` JSON
        #[arg(long)]
        port_only: bool,
    },
    /// Inspect a compiled `.ybc` or `.json` bundle
    Inspect {
        /// Path to `.ybc` or `.json` bundle
        bundle: PathBuf,
    },
    /// Tokenize a `.yuai` or shell snippet into syntax-highlighting JSON tokens
    Tokenize {
        /// Path to source file
        input: PathBuf,
        /// Language ("yuai" or "sh")
        #[arg(short, long, default_value = "yuai")]
        lang: String,
    },
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = InternalCli::parse();
    match cli.command {
        InternalCommands::Conformance {
            manifest,
            drivers,
            json,
            min_coverage,
            strict,
        } => {
            let port_def = load_single_port(&manifest)?;
            let mut loaded: Vec<(String, String)> = Vec::new();
            for d in &drivers {
                loaded.push((d.display().to_string(), fs::read_to_string(d)?));
            }
            let refs: Vec<(&str, &str)> = loaded
                .iter()
                .map(|(p, s)| (p.as_str(), s.as_str()))
                .collect();
            let report = conformance::check_conformance(&port_def, &refs);
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print!("{}", report.format_human());
            }
            let failed_anti = strict && !report.anti_patterns.is_empty();
            let failed_cov = (strict || min_coverage > 0.0)
                && report.component_coverage_pct + f64::EPSILON < min_coverage;
            if failed_anti || failed_cov {
                std::process::exit(1);
            }
        }
        InternalCommands::GenDriver {
            manifest,
            lang,
            out,
        } => {
            let port_def = load_single_port(&manifest)?;
            let driver_lang = conformance::DriverLang::parse(&lang)?;
            let code = conformance::generate_driver_scaffold(&port_def, driver_lang);
            if let Some(out_path) = out {
                fs::write(&out_path, &code)?;
                eprintln!(
                    "Generated {} driver registry ({} components) -> {}",
                    port_def.name,
                    port_def.components.len(),
                    out_path.display()
                );
            } else {
                print!("{}", code);
            }
        }
        InternalCommands::ToJson {
            input,
            out,
            port_manifests,
            port_only,
        } => {
            let is_manifest = input
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|n| n.ends_with(".port.yuai") || n.ends_with(".pack.yuai"));
            let bundle = if input.extension().and_then(|s| s.to_str()) == Some("ybc") {
                Bundle::from_bytes(&fs::read(&input)?)?
            } else if is_manifest {
                let src = fs::read_to_string(&input)?;
                let extra_ports = if !port_manifests.is_empty() {
                    yuai::ports::load_port_manifests(&port_manifests)?
                } else {
                    Vec::new()
                };
                yuai::compiler::compile_with_ports(&src, &extra_ports)?
            } else if !port_manifests.is_empty() {
                let extra_ports = yuai::ports::load_port_manifests(&port_manifests)?;
                compile_file_with_ports(&input, &extra_ports)?
            } else {
                compile_file(&input)?
            };
            let json = if port_only {
                let first = bundle
                    .ports
                    .first()
                    .ok_or_else(|| format!("no port/pack found in {}", input.display()))?;
                serde_json::to_string_pretty(first)?
            } else {
                serde_json::to_string_pretty(&bundle)?
            };
            if let Some(out_path) = out {
                fs::write(&out_path, &json)?;
                eprintln!("Wrote JSON -> {} ({} bytes)", out_path.display(), json.len());
            } else {
                println!("{}", json);
            }
        }
        InternalCommands::Inspect { bundle: path } => {
            let bundle = if path.extension().and_then(|s| s.to_str()) == Some("json") {
                serde_json::from_str::<Bundle>(&fs::read_to_string(&path)?)?
            } else {
                Bundle::from_bytes(&fs::read(&path)?)?
            };
            println!("Yuai Bundle v{}", bundle.version);
            println!("  Entry:      {}", bundle.entry);
            println!("  Components: {}", bundle.components.len());
            println!("  Sources:    {}", bundle.sources.len());
            println!("  Ports:      {}", bundle.ports.len());
            println!("  Targets:    {}", bundle.targets.len());
            println!("  Styles:     {}", bundle.styles.len());
        }
        InternalCommands::Tokenize { input, lang } => {
            let src = fs::read_to_string(&input)?;
            let tokens = highlight::tokenize(&src, &lang);
            println!("{}", serde_json::to_string_pretty(&tokens)?);
        }
    }
    Ok(())
}

fn load_single_port(path: &Path) -> Result<yuai::ir::PortDef, Box<dyn std::error::Error>> {
    if path.extension().and_then(|s| s.to_str()) == Some("json") {
        let raw = fs::read_to_string(path)?;
        if let Ok(port) = serde_json::from_str::<yuai::ir::PortDef>(&raw) {
            return Ok(port);
        }
        let bundle: Bundle = serde_json::from_str(&raw)?;
        bundle
            .ports
            .into_iter()
            .next()
            .ok_or_else(|| format!("no port/pack found in {}", path.display()).into())
    } else {
        let bundle = compile_file(path)?;
        bundle
            .ports
            .into_iter()
            .next()
            .ok_or_else(|| format!("no port/pack found in {}", path.display()).into())
    }
}
