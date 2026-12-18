use clap::{Parser, Subcommand};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use yuai::codegen;
use yuai::conformance;
use yuai::dev;
use yuai::highlight;
use yuai::html;
use yuai::lsp;
use yuai::ports;
use yuai::protocol::{DemandOp, InputEvent, Route, Target};
use yuai::tui;
use yuai::value::Value;
use yuai::{compile_file, compile_file_with_ports, Bundle, Vm};

#[derive(Parser)]
#[command(name = "yuai", version, about = "Yuai UI language compiler & bytecode runner")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Scaffold a new runnable Yuai project
    New {
        /// Project directory name (e.g. "my-app")
        name: PathBuf,
        /// Backend source SDK language (rust, ts, elixir, ruby, python, go, php, dotnet, jvm, swift, crystal, cpp, zig)
        #[arg(long, default_value = "rust")]
        source: String,
        /// Primary UI target (web, htmx, ratatui, gtk4, gpui, swiftui, compose, winui, garnet)
        #[arg(long, default_value = "web")]
        target: String,
    },
    /// Compile a .yuai file into a .ybc bytecode bundle, .css stylesheet, and .manifest.json
    Compile {
        /// Input .yuai source file
        input: PathBuf,
        /// Output directory (defaults to input file's directory)
        #[arg(short, long)]
        out_dir: Option<PathBuf>,
        /// External `.port.json` manifest files (in addition to `yuai.toml` auto-discovery)
        #[arg(short = 'p', long = "port-manifest")]
        port_manifests: Vec<PathBuf>,
    },
    /// Export any `.yuai` file (app, module, `.port.yuai`, or `.pack.yuai`) or `.ybc` bundle to JSON
    ToJson {
        /// Path to `.yuai` source file or `.ybc` bundle
        input: PathBuf,
        /// Optional output file (defaults to stdout)
        #[arg(short, long)]
        out: Option<PathBuf>,
        /// External port/pack manifest files (`.port.yuai`, `.pack.yuai`, `.port.json`)
        #[arg(short = 'p', long = "port-manifest")]
        port_manifests: Vec<PathBuf>,
        /// Emit only the first `PortDef` object instead of the full `Bundle` JSON
        #[arg(long)]
        port_only: bool,
    },
    /// Inspect a compiled .ybc or .json bundle
    Inspect {
        /// Path to .ybc bundle
        bundle: PathBuf,
    },
    /// Check a .yuai source or precompiled .ybc bundle against target port capabilities
    Check {
        /// Path to .yuai source or .ybc bundle
        input: PathBuf,
        /// Comma-separated list of target ports (e.g. "web,garnet"); defaults to `targets` in `yuai.toml`
        #[arg(short, long, value_delimiter = ',')]
        targets: Vec<String>,
        /// External `.port.json` manifest files (e.g. from `yuai-target-garnet/garnet.port.json`)
        #[arg(short = 'p', long = "port-manifest")]
        port_manifests: Vec<PathBuf>,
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
    /// Run declarative `test "..." { ... }` blocks in a `.yuai` file or `.ybc` bundle
    Test {
        /// Path to .yuai source or .ybc bundle
        input: PathBuf,
    },
    /// Emit the language-agnostic Contract Spec JSON for external language libraries
    Spec {
        /// Path to .yuai source or .ybc bundle
        input: PathBuf,
        /// Optional output file (defaults to stdout)
        #[arg(short, long)]
        out: Option<PathBuf>,
    },
    /// Pipe the Contract Spec JSON into an external codegen plugin (e.g. `yuai-codegen-ts`)
    Codegen {
        /// Path to .yuai source or .ybc bundle
        input: PathBuf,
        /// External codegen plugin executable (receives ContractSpec JSON on stdin, writes code to stdout)
        #[arg(short, long)]
        plugin: String,
        /// Optional output file (defaults to stdout)
        #[arg(short, long)]
        out: Option<PathBuf>,
    },
    /// Tokenize a .yuai or shell snippet into syntax-highlighting JSON tokens
    Tokenize {
        /// Path to source file
        input: PathBuf,
        /// Language ("yuai" or "sh")
        #[arg(short, long, default_value = "yuai")]
        lang: String,
    },
    /// Build a static, SEO-indexable HTML site + .ybc + .css + embedded .ysnap for client hydration
    BuildStatic {
        /// Path to entry .yuai source file
        input: PathBuf,
        /// Output directory (e.g. "dist" or ".")
        #[arg(short, long)]
        out_dir: PathBuf,
        /// Optional JSON data fixtures resolved at build time
        #[arg(short, long)]
        data: Option<PathBuf>,
        /// Document <title>
        #[arg(long, default_value = "Yuai App")]
        title: String,
        /// Document <meta name="description">
        #[arg(long, default_value = "Built with Yuai")]
        description: String,
        /// Optional ES module script path for client-side Wasm hydration (e.g. "./hydrate.mjs")
        #[arg(long)]
        hydrate_script: Option<String>,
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
        Commands::New {
            name,
            source,
            target,
        } => {
            scaffold_project(&name, &source, &target)?;
        }
        Commands::Compile {
            input,
            out_dir,
            port_manifests,
        } => {
            let extra_ports = ports::load_port_manifests(&port_manifests)?;
            let bundle = compile_file_with_ports(&input, &extra_ports)?;
            let bytes = bundle.to_bytes()?;

            let stem = input
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("app");
            let dir = out_dir.unwrap_or_else(|| {
                input
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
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

        Commands::ToJson {
            input,
            out,
            port_manifests,
            port_only,
        } => {
            let mut bundle = if input.extension().and_then(|s| s.to_str()) == Some("ybc") {
                Bundle::from_bytes(&fs::read(&input)?)?
            } else if input.extension().and_then(|s| s.to_str()) == Some("json") {
                Bundle::from_json(&fs::read_to_string(&input)?)?
            } else {
                let extra_ports = ports::load_port_manifests(&port_manifests)?;
                let raw = fs::read_to_string(&input)?;
                // Prefer single-file compilation so sibling `.port.yuai`/`.pack.yuai` files
                // in the same directory do not cross-contaminate each other's JSON output.
                let mut b = match yuai::compile_with_ports(&raw, &extra_ports) {
                    Ok(single) => single,
                    Err(_) => compile_file_with_ports(&input, &extra_ports)?,
                };
                // Strip external reference ports passed via `-p` that were not declared by this file
                if !extra_ports.is_empty() {
                    let external_names: std::collections::BTreeSet<String> = extra_ports
                        .iter()
                        .map(|p| p.name.to_ascii_lowercase())
                        .collect();
                    let kept_ports: Vec<_> = b
                        .ports
                        .iter()
                        .filter(|p| !external_names.contains(&p.name.to_ascii_lowercase()))
                        .cloned()
                        .collect();
                    if !kept_ports.is_empty() {
                        b.ports = kept_ports;
                        b.widgets.retain(|w| {
                            let owner = w
                                .provider_pack
                                .as_deref()
                                .or(w.provider_port.as_deref());
                            owner
                                .map(|o| !external_names.contains(&o.to_ascii_lowercase()))
                                .unwrap_or(true)
                        });
                    }
                }
                b
            };
            let _ = &mut bundle;
            let json = if port_only {
                let p = bundle
                    .ports
                    .first()
                    .ok_or("no `port` or `pack` declaration found in input")?;
                serde_json::to_string_pretty(p)?
            } else {
                bundle.to_json_pretty()?
            };
            if let Some(path) = out {
                fs::write(&path, &json)?;
                println!("Wrote JSON -> {} ({} bytes)", path.display(), json.len());
            } else {
                println!("{}", json);
            }
        }

        Commands::Inspect { bundle: path } => {
            let bundle = if path.extension().and_then(|s| s.to_str()) == Some("json") {
                Bundle::from_json(&fs::read_to_string(&path)?)?
            } else {
                let bytes = fs::read(&path)?;
                Bundle::from_bytes(&bytes)?
            };
            println!("Bundle: {}", path.display());
            println!("{}", serde_json::to_string_pretty(&bundle.manifest_json())?);
        }

        Commands::Check {
            input,
            targets,
            port_manifests,
        } => {
            let discovered = ports::discover_project_config(&input);
            let effective_targets = if targets.is_empty() {
                discovered.targets
            } else {
                targets
            };
            if effective_targets.is_empty() {
                return Err("no targets specified (pass `--targets web,garnet` or set `targets = [...]` in `yuai.toml`)".into());
            }
            let mut extra_ports = ports::load_port_manifests(&port_manifests)?;
            extra_ports.extend(discovered.ports);

            if input.extension().and_then(|s| s.to_str()) == Some("ybc") {
                let bundle = Bundle::from_bytes(&fs::read(&input)?)?;
                let mut total_gaps = 0usize;
                for t in &effective_targets {
                    let gaps = ports::check_bundle_against_port_with_extras(&bundle, t, &extra_ports)?;
                    for g in &gaps {
                        eprintln!("error[E0101]: {}", g);
                    }
                    total_gaps += gaps.len();
                }
                if total_gaps == 0 {
                    println!(
                        "OK: {} satisfies all requires for targets [{}]",
                        input.display(),
                        effective_targets.join(", ")
                    );
                } else {
                    std::process::exit(1);
                }
            } else {
                let diags = ports::check_file_with_ports(&input, &effective_targets, &extra_ports)?;
                if diags.is_empty() {
                    println!(
                        "OK: {} is compatible with targets [{}]",
                        input.display(),
                        effective_targets.join(", ")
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

        Commands::Test { input } => {
            let bundle = if input.extension().and_then(|s| s.to_str()) == Some("ybc") {
                Bundle::from_bytes(&fs::read(&input)?)?
            } else {
                compile_file(&input)?
            };
            let outcomes = yuai::test_runner::run_bundle_tests(&bundle);
            let mut failed = 0usize;
            for o in &outcomes {
                if o.passed {
                    println!("  ok   {}", o.name);
                } else {
                    failed += 1;
                    eprintln!("  FAIL {} — {}", o.name, o.error.as_deref().unwrap_or(""));
                }
            }
            println!(
                "\n{} passed, {} failed ({} total)",
                outcomes.len() - failed,
                failed,
                outcomes.len()
            );
            if failed > 0 {
                std::process::exit(1);
            }
        }

        Commands::Spec { input, out } => {
            let bundle = if input.extension().and_then(|s| s.to_str()) == Some("ybc") {
                Bundle::from_bytes(&fs::read(&input)?)?
            } else {
                compile_file(&input)?
            };
            let spec_json = codegen::contract_spec_json(&bundle)?;
            if let Some(path) = out {
                fs::write(&path, &spec_json)?;
                println!("Wrote contract spec -> {}", path.display());
            } else {
                println!("{}", spec_json);
            }
        }

        Commands::Codegen { input, plugin, out } => {
            let bundle = if input.extension().and_then(|s| s.to_str()) == Some("ybc") {
                Bundle::from_bytes(&fs::read(&input)?)?
            } else {
                compile_file(&input)?
            };
            let generated = codegen::run_codegen_plugin(&bundle, &plugin)?;
            if let Some(path) = out {
                fs::write(&path, &generated)?;
                println!("Generated bindings -> {}", path.display());
            } else {
                print!("{}", generated);
            }
        }

        Commands::Tokenize { input, lang } => {
            let src = fs::read_to_string(&input)?;
            let tokens = highlight::tokenize(&src, &lang);
            println!("{}", serde_json::to_string_pretty(&tokens)?);
        }

        Commands::BuildStatic {
            input,
            out_dir,
            data,
            title,
            description,
            hydrate_script,
        } => {
            let bundle = compile_file(&input)?;
            let bundle_bytes = bundle.to_bytes()?;
            let css = html::compile_css(&bundle);

            let fixtures: BTreeMap<String, serde_json::Value> = match data {
                Some(p) => serde_json::from_str(&fs::read_to_string(p)?)?,
                None => BTreeMap::new(),
            };

            let (mut vm, mut out) =
                Vm::init_with_target(bundle, Route::default(), Target::web_desktop());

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
                        }
                        | DemandOp::Refresh {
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
                    if let Some(val) = fixtures.get(&demand_id).or_else(|| fixtures.get(&key)) {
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

            let snap = vm.snapshot()?;
            let index_html = html::render_static_document(
                &vm.rendered,
                &snap,
                &title,
                &description,
                "./app.css",
                hydrate_script.as_deref(),
            );

            fs::create_dir_all(&out_dir)?;
            fs::write(out_dir.join("index.html"), &index_html)?;
            fs::write(out_dir.join("app.ybc"), &bundle_bytes)?;
            fs::write(out_dir.join("app.css"), &css)?;
            fs::write(
                out_dir.join("app.spec.json"),
                codegen::contract_spec_json(&vm.bundle)?,
            )?;

            println!("Built static-hydrated Yuai site in {}:", out_dir.display());
            println!("  index.html    ({} bytes, snapshot {} bytes)", index_html.len(), snap.len());
            println!("  app.ybc       ({} bytes)", bundle_bytes.len());
            println!("  app.css       ({} bytes)", css.len());
            println!("  app.spec.json");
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
                    if let Some(val) = fixtures.get(&demand_id).or_else(|| fixtures.get(&key)) {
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
        Commands::Conformance {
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
        Commands::GenDriver {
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

fn scaffold_project(
    dir: &Path,
    source_lang: &str,
    target_name: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let app_dir = dir.join("app");
    fs::create_dir_all(&app_dir)?;

    let project_name = dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("yuai-app");

    let yuai_toml = format!(
        "[project]\nname = \"{}\"\nentry = \"app/main.yuai\"\ntargets = [\"{}\"]\n",
        project_name, target_name
    );
    fs::write(dir.join("yuai.toml"), yuai_toml)?;

    let main_yuai = r##"type Note {
  id: ID
  text: String
}

source Notes {
  query list() : List(Note)
  command add(text: String) : Result(Note, String) invalidates [list]
}

component Main {
  signal draft = ""
  signal notes => Notes.list()
  signal add = Notes.add

  style page {
    padding: 24px;
    gap: 12px;
    when target {
      Target.scheme == "dark" => { color: #f5f2eb; }
    }
  }

  render {
    <Column::page>
      <Heading>"Welcome to Yuai"</Heading>
      <Row>
        <Input bind={draft} placeholder="Add a note..." />
        <Button
          disabled={draft == "" || add is Running}
          onClick={add(text: draft); draft = ""}
        >
          {if add is Running { "Saving..." } else { "Add" }}
        </Button>
      </Row>
      {when notes {
        Pending => <Text>"Loading notes..."</Text>
        Ready(items) => {
          for item of items key item.id {
            <Text>"• #{item.text}"</Text>
          }
        }
        Failed(err) => <Text>"Error: #{err}"</Text>
      }}
    </Column>
  }

  test "renders notes and submits bound draft" {
    provide Notes.list() [{ id: "1", text: "Aloha" }]
    expect <Text>"• Aloha"</Text>
    send input("Ship Yuai") <Input />
    send click() <Button>"Add"</Button>
    expect <Button>"Saving..."</Button>
  }
}
"##;
    fs::write(app_dir.join("main.yuai"), main_yuai)?;

    let readme = format!(
        "# {project_name}\n\nScaffolded with `yuai new --source {source_lang} --target {target_name}`.\n\n## Quick start\n\n```bash\nyuai test app/main.yuai\nyuai dev app/main.yuai --port 3000\nyuai compile app/main.yuai\n```\n\nPair with:\n- Source SDK: `yuai-design/yuai-source-{source_lang}`\n- Target SDK: `yuai-design/yuai-target-{target_name}`\n- VM Continuity Bridge: `yuai-design/yuai-bridge` (`yuai-wire/v1`)\n"
    );
    fs::write(dir.join("README.md"), readme)?;

    println!(
        "Created Yuai project `{}` (source: {}, target: {})",
        dir.display(),
        source_lang,
        target_name
    );
    println!("Next steps:\n  cd {}\n  yuai test app/main.yuai\n  yuai dev app/main.yuai", dir.display());
    Ok(())
}
