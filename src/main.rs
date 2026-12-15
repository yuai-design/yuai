use clap::{Parser, Subcommand};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use yuai::codegen;
use yuai::dev;
use yuai::html;
use yuai::lsp;
use yuai::ports;
use yuai::protocol::{DemandOp, InputEvent, Route, Target};
use yuai::tui;
use yuai::value::Value;
use yuai::{compile_file, Bundle, Vm};

#[derive(Parser)]
#[command(name = "yuai", version, about = "Yuai UI language compiler & bytecode runner")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Compile a .yuai file into a .ybc bytecode bundle, .css stylesheet, and .manifest.json
    Compile {
        /// Input .yuai source file
        input: PathBuf,
        /// Output directory (defaults to input file's directory)
        #[arg(short, long)]
        out_dir: Option<PathBuf>,
    },
    /// Inspect a compiled .ybc bytecode bundle
    Inspect {
        /// Path to .ybc bundle
        bundle: PathBuf,
    },
    /// Check a .yuai source or precompiled .ybc bundle against target port capabilities
    Check {
        /// Path to .yuai source or .ybc bundle
        input: PathBuf,
        /// Comma-separated list of target ports (e.g. "web,ios,tui")
        #[arg(short, long, value_delimiter = ',', required = true)]
        targets: Vec<String>,
    },
    /// Automatically wrap target-incompatible style rules in `when target { ... }` blocks
    Fix {
        /// Path to .yuai source file
        input: PathBuf,
        /// Comma-separated list of target ports (e.g. "web,ios,tui")
        #[arg(short, long, value_delimiter = ',', required = true)]
        targets: Vec<String>,
        /// Write the rewritten source back to the file in place (otherwise prints to stdout)
        #[arg(short, long)]
        write: bool,
    },
    /// Emit the language-agnostic Contract Spec JSON for external codegen/integration libraries
    Spec {
        /// Path to .yuai source or .ybc bundle
        input: PathBuf,
        /// Optional output file (defaults to stdout)
        #[arg(short, long)]
        out: Option<PathBuf>,
    },
    /// Generate typed external data source provider bindings (json, crystal, ts, rust, swift, or --plugin)
    Codegen {
        /// Path to .yuai source or .ybc bundle
        input: PathBuf,
        /// Built-in target language: json, crystal, ts, rust, or swift
        #[arg(short, long, default_value = "json")]
        lang: String,
        /// External codegen plugin executable (receives ContractSpec JSON on stdin, emits code on stdout)
        #[arg(short, long)]
        plugin: Option<String>,
        /// Optional output file (defaults to stdout)
        #[arg(short, long)]
        out: Option<PathBuf>,
    },
    /// Run the Yuai Language Server (LSP over stdio)
    Lsp {
        /// Default target ports for port-compatibility diagnostics
        #[arg(short, long, value_delimiter = ',', default_value = "web,ios,macos,tui")]
        targets: Vec<String>,
    },
    /// Start a local state-preserving hot-reload dev server
    Dev {
        /// Entry .yuai source file
        input: PathBuf,
        /// Optional JSON data fixtures file
        #[arg(short, long)]
        data: Option<PathBuf>,
        /// Port to listen on
        #[arg(short, long, default_value_t = 3000)]
        port: u16,
    },
    /// Run a local render pass on a .yuai or .ybc file with optional JSON data fixtures
    Render {
        /// Path to .yuai source or .ybc bundle
        input: PathBuf,
        /// Optional JSON file mapping "Source.query" -> response value
        #[arg(short, long)]
        data: Option<PathBuf>,
        /// Output driver: "html" or "tui"
        #[arg(long, default_value = "html")]
        driver: String,
        /// Optional form factor override ("mobile", "tablet", "desktop", "terminal")
        #[arg(long)]
        form: Option<String>,
        /// Optional color scheme override ("light", "dark")
        #[arg(long)]
        scheme: Option<String>,
        /// Optional logical viewport width override
        #[arg(long)]
        width: Option<u32>,
        /// Route path (default "/")
        #[arg(short, long, default_value = "/")]
        route: String,
        /// Include embedded base64 snapshot in HTML output
        #[arg(long)]
        snapshot: bool,
        /// Disable ANSI colors in TUI output
        #[arg(long)]
        no_color: bool,
    },
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();

    match cli.command {
        Commands::Compile { input, out_dir } => {
            let bundle = compile_file(&input)?;
            let bytes = bundle.to_bytes()?;

            let stem = input
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("app");
            let dir = out_dir.unwrap_or_else(|| {
                input
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| PathBuf::from("."))
            });
            fs::create_dir_all(&dir)?;

            let ybc_path = dir.join(format!("{}.ybc", stem));
            let css_path = dir.join(format!("{}.css", stem));
            let manifest_path = dir.join(format!("{}.manifest.json", stem));

            let css = html::compile_css(&bundle);
            fs::write(&ybc_path, &bytes)?;
            fs::write(&css_path, &css)?;
            fs::write(
                &manifest_path,
                serde_json::to_string_pretty(&bundle.manifest_json())?,
            )?;

            println!("Compiled {}:", input.display());
            println!("  bundle:   {} ({} bytes)", ybc_path.display(), bytes.len());
            println!("  css:      {} ({} bytes)", css_path.display(), css.len());
            println!("  manifest: {}", manifest_path.display());
        }

        Commands::Inspect { bundle: path } => {
            let bytes = fs::read(&path)?;
            let bundle = Bundle::from_bytes(&bytes)?;
            println!("Bundle: {} ({} bytes)", path.display(), bytes.len());
            println!("{}", serde_json::to_string_pretty(&bundle.manifest_json())?);
        }

        Commands::Check { input, targets } => {
            if input.extension().and_then(|s| s.to_str()) == Some("ybc") {
                let bundle = Bundle::from_bytes(&fs::read(&input)?)?;
                let mut total_gaps = 0usize;
                for t in &targets {
                    let gaps = ports::check_bundle_against_port(&bundle, t)?;
                    for g in &gaps {
                        eprintln!("error[E0101]: {}", g);
                    }
                    total_gaps += gaps.len();
                }
                if total_gaps == 0 {
                    println!(
                        "OK: {} satisfies all requires for targets [{}]",
                        input.display(),
                        targets.join(", ")
                    );
                } else {
                    std::process::exit(1);
                }
            } else {
                let src = fs::read_to_string(&input)?;
                let diags = ports::check_source(&src, &targets)?;
                if diags.is_empty() {
                    println!(
                        "OK: {} is compatible with targets [{}]",
                        input.display(),
                        targets.join(", ")
                    );
                } else {
                    let path_str = input.display().to_string();
                    for d in &diags {
                        eprint!("{}", d.format_pretty(&path_str));
                    }
                    std::process::exit(1);
                }
            }
        }

        Commands::Fix {
            input,
            targets,
            write,
        } => {
            let src = fs::read_to_string(&input)?;
            let res = ports::fix_source(&src, &targets)?;
            if write {
                fs::write(&input, &res.rewritten)?;
                println!(
                    "Fixed {} ({} style rule(s) scoped into `when target`)",
                    input.display(),
                    res.moved_props
                );
            } else {
                print!("{}", res.rewritten);
            }
            if !res.unfixable.is_empty() {
                let path_str = input.display().to_string();
                for d in &res.unfixable {
                    eprint!("{}", d.format_pretty(&path_str));
                }
                std::process::exit(1);
            }
        }

        Commands::Spec { input, out } => {
            let bundle = if input.extension().and_then(|s| s.to_str()) == Some("ybc") {
                Bundle::from_bytes(&fs::read(&input)?)?
            } else {
                compile_file(&input)?
            };
            let spec_json = codegen::generate_bindings(&bundle, "json")?;
            if let Some(path) = out {
                fs::write(&path, &spec_json)?;
                println!("Wrote contract spec -> {}", path.display());
            } else {
                println!("{}", spec_json);
            }
        }

        Commands::Codegen {
            input,
            lang,
            plugin,
            out,
        } => {
            let bundle = if input.extension().and_then(|s| s.to_str()) == Some("ybc") {
                Bundle::from_bytes(&fs::read(&input)?)?
            } else {
                compile_file(&input)?
            };
            let generated = if let Some(plugin_cmd) = plugin {
                codegen::run_codegen_plugin(&bundle, &plugin_cmd)?
            } else {
                codegen::generate_bindings(&bundle, &lang)?
            };
            if let Some(path) = out {
                fs::write(&path, &generated)?;
                println!("Generated bindings -> {}", path.display());
            } else {
                print!("{}", generated);
            }
        }

        Commands::Lsp { targets } => {
            lsp::run_stdio(targets)?;
        }

        Commands::Dev { input, data, port } => {
            dev::run_dev_server(input, data, port)?;
        }

        Commands::Render {
            input,
            data,
            driver,
            form,
            scheme,
            width,
            route,
            snapshot,
            no_color,
        } => {
            let bundle = if input.extension().and_then(|s| s.to_str()) == Some("ybc") {
                Bundle::from_bytes(&fs::read(&input)?)?
            } else {
                compile_file(&input)?
            };

            let fixtures: BTreeMap<String, serde_json::Value> = match data {
                Some(p) => serde_json::from_str(&fs::read_to_string(p)?)?,
                None => BTreeMap::new(),
            };

            let mut target = if driver == "tui" {
                Target::tui()
            } else {
                Target::web_desktop()
            };
            if let Some(f) = form {
                target.form = f;
            }
            if let Some(s) = scheme {
                target.scheme = s;
            }
            if let Some(w) = width {
                target.width = w;
            }

            let (mut vm, mut out) = Vm::init_with_target(
                bundle,
                Route {
                    path: route,
                    params: BTreeMap::new(),
                },
                target,
            );

            // Resolve demands using fixture map (keyed by "Source.query")
            for _ in 0..8 {
                let pending: Vec<_> = out
                    .demands
                    .iter()
                    .filter_map(|d| match d {
                        DemandOp::Subscribe {
                            demand_id,
                            source,
                            query,
                            ..
                        } => Some((demand_id.clone(), format!("{}.{}", source, query))),
                        _ => None,
                    })
                    .collect();

                if pending.is_empty() {
                    break;
                }

                let mut any_resolved = false;
                for (demand_id, key) in pending {
                    if let Some(val) = fixtures.get(&key) {
                        out = vm.dispatch(InputEvent::DataResult {
                            demand_id,
                            ok: true,
                            value: Value::from_json(val),
                        });
                        any_resolved = true;
                    }
                }
                if !any_resolved {
                    break;
                }
            }

            match driver.as_str() {
                "tui" => {
                    println!("{}", tui::render_tui(&vm.bundle, &vm.rendered, !no_color));
                }
                _ => {
                    let snap_bytes = if snapshot { Some(vm.snapshot()?) } else { None };
                    let rendered = html::render_ssr_fragment(
                        &vm.bundle,
                        &vm.rendered,
                        snap_bytes.as_deref(),
                    );
                    println!("{}", rendered);
                }
            }
        }
    }

    Ok(())
}
