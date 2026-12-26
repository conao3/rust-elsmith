mod report;

use std::env;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::error::ErrorKind;
use clap::{Parser, Subcommand, ValueEnum};
use elsmith::catalog::{self, Catalog};
use elsmith::project::{self, DiagnosticFilter, Environment, UserConfig};
use elsmith::{elisp_header, lsp, trust};
use serde_json::{Value, json};
use unicode_width::UnicodeWidthStr;

const MAX_CHECK_FILE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Parser)]
#[command(
    version,
    about,
    propagate_version = true,
    disable_help_subcommand = true
)]
struct Cli {
    /// Format CLI reports. SARIF is available for checks only.
    #[arg(long, visible_alias = "format", global = true, value_enum, default_value_t = Output::Json)]
    output: Output,
    /// Write server diagnostic logs to standard error when --log-file is not set.
    #[arg(long, global = true)]
    debug: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Clone, Copy, ValueEnum)]
enum Output {
    /// Pretty-printed JSON object.
    Json,
    /// Tab-separated key-value lines, followed by one line per diagnostic or root.
    Text,
    /// Aligned ASCII tables.
    Table,
    /// SARIF 2.1.0 for code scanning.
    Sarif,
}

#[derive(Subcommand)]
enum Command {
    /// Run the stdio language server.
    #[command(subcommand)]
    Server(Server),
    /// Run static checks on Emacs Lisp files.
    Check(Check),
    /// Build or inspect the cached Emacs symbol catalog.
    #[command(subcommand)]
    Catalog(CatalogCommand),
    /// View or modify trusted workspace roots.
    #[command(subcommand)]
    Trust(Trust),
}

#[derive(Subcommand)]
#[command(disable_help_subcommand = true)]
enum CatalogCommand {
    /// Extract or load the symbol catalog for an Emacs installation.
    BuildCatalog {
        /// Absolute path to the Emacs executable.
        #[arg(long, value_name = "PATH")]
        emacs: Option<PathBuf>,
        /// Rebuild the catalog even when a valid cache entry exists.
        #[arg(long)]
        force: bool,
    },
    /// Display metadata for an existing cached Emacs catalog.
    ShowCatalog {
        /// Absolute path to the Emacs executable.
        #[arg(long, value_name = "PATH")]
        emacs: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
#[command(disable_help_subcommand = true)]
enum Server {
    /// Start the LSP server over standard input and standard output.
    RunServer {
        /// Absolute path to the Emacs executable.
        #[arg(long, value_name = "PATH")]
        emacs: Option<PathBuf>,
        /// Append server logs to PATH.
        #[arg(long, value_name = "PATH")]
        log_file: Option<PathBuf>,
        /// Suppress a diagnostic code (repeatable), e.g. --disable missing-require.
        #[arg(long = "disable", value_name = "CODE")]
        disable: Vec<String>,
    },
}

#[derive(clap::Args)]
#[command(subcommand_negates_reqs = true, args_conflicts_with_subcommands = true)]
struct Check {
    /// Project directory to index and check recursively.
    #[arg(required = true)]
    dir: Option<PathBuf>,
    #[command(flatten)]
    options: CheckOptions,
    #[command(subcommand)]
    command: Option<CheckCommand>,
}

#[derive(Subcommand)]
enum CheckCommand {
    /// Check a single Emacs Lisp source file and print a static diagnostic report.
    CheckFile {
        /// Read PATH, or use - for standard input.
        #[arg(long, value_name = "PATH")]
        file: PathBuf,
        /// Index DIR and read its elsmith.toml. The default is the nearest directory above the file
        /// with elsmith.toml, Keg, Eask, Cask or .git. Standard input has no default.
        #[arg(long, value_name = "DIR")]
        workspace_root: Option<PathBuf>,
        #[command(flatten)]
        options: Box<CheckOptions>,
    },
}

#[derive(Subcommand)]
#[command(disable_help_subcommand = true)]
enum Trust {
    /// List all canonical directories in the user trust allowlist.
    ListRoots,
    /// Add a directory to the user trust allowlist.
    AddRoot {
        /// Directory to add to the allowlist.
        #[arg(long, value_name = "DIR")]
        path: PathBuf,
        /// Allow the filesystem root, the home directory or a parent of the home directory.
        #[arg(long)]
        force: bool,
    },
    /// Remove a directory from the user trust allowlist.
    RemoveRoot {
        /// Directory to remove from the allowlist.
        #[arg(long, value_name = "DIR")]
        path: PathBuf,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum CheckFailure {
    /// Exit with status 1 when any error diagnostic is reported.
    Error,
    /// Exit with status 1 when any warning or error diagnostic is reported.
    Warning,
}

impl CheckFailure {
    fn matches(self, diagnostics: &Value) -> bool {
        diagnostics.as_array().is_some_and(|items| {
            items.iter().any(|item| match item["Severity"].as_str() {
                Some("error") => true,
                Some("warning") => matches!(self, Self::Warning),
                _ => false,
            })
        })
    }
}

fn read_checked_source(path: &Path) -> io::Result<String> {
    let (label, mut bytes) = if path == Path::new("-") {
        let mut buf = Vec::new();
        io::stdin()
            .lock()
            .take((MAX_CHECK_FILE_BYTES + 1) as u64)
            .read_to_end(&mut buf)?;
        ("<stdin>".to_owned(), buf)
    } else {
        let label = path.display().to_string();
        let meta = fs::metadata(path)?;
        if meta.len() > MAX_CHECK_FILE_BYTES as u64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{label} exceeds the 4 MiB size limit"),
            ));
        }
        let mut buf = Vec::new();
        fs::File::open(path)?
            .take((MAX_CHECK_FILE_BYTES + 1) as u64)
            .read_to_end(&mut buf)?;
        (label, buf)
    };
    if bytes.len() > MAX_CHECK_FILE_BYTES {
        bytes.clear();
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{label} exceeds the 4 MiB size limit"),
        ));
    }
    String::from_utf8(bytes).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{label} is not valid UTF-8"),
        )
    })
}

#[derive(clap::Args)]
struct CheckOptions {
    /// Absolute path to the Emacs executable whose symbol catalog is loaded or built.
    #[arg(long, value_name = "PATH")]
    emacs: Option<PathBuf>,
    /// Skip the Emacs catalog and the checks that need it.
    #[arg(long, conflicts_with = "emacs")]
    no_catalog: bool,
    /// Print the report and exit 1 if diagnostics meet this severity.
    #[arg(long, value_enum)]
    fail_on: Option<CheckFailure>,
    /// Suppress a static diagnostic code (repeatable), e.g. --disable unused-local.
    #[arg(long = "disable", value_name = "CODE")]
    disable: Vec<String>,
    /// Suppress warnings recorded in FILE.
    #[arg(long, value_name = "FILE", conflicts_with = "write_baseline")]
    baseline: Option<PathBuf>,
    /// Save the current warnings as a baseline.
    #[arg(long, value_name = "FILE")]
    write_baseline: Option<PathBuf>,
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn check_root(explicit: Option<&Path>, file: Option<&Path>) -> io::Result<Option<PathBuf>> {
    if let Some(root) = explicit {
        let real = fs::canonicalize(root).map_err(|err| {
            io::Error::new(
                err.kind(),
                format!("--workspace-root {}: {err}", root.display()),
            )
        })?;
        if !real.is_dir() {
            return Err(invalid(format!(
                "--workspace-root must be a directory: {}",
                root.display()
            )));
        }
        return Ok(Some(real));
    }
    Ok(file
        .and_then(Path::parent)
        .and_then(|dir| project::workspace_ancestors(dir).next())
        .map(Path::to_owned))
}

fn check_catalog(
    options: &CheckOptions,
    user: &UserConfig,
    root: Option<&Path>,
) -> io::Result<Option<Catalog>> {
    if options.no_catalog {
        return Ok(None);
    }
    let explicit = options.emacs.as_deref();
    let configured = user.emacs_path.as_deref();
    let emacs = match catalog::locate_emacs(explicit, configured, &excluded_roots(root)) {
        Ok(emacs) => emacs,
        Err(err) if err.kind() == io::ErrorKind::NotFound && explicit.or(configured).is_none() => {
            return Ok(None);
        }
        Err(err) => return Err(err),
    };
    catalog::cache_dir()
        .and_then(|cache| Catalog::load_or_build(&emacs, &cache, false))
        .map(|built| Some(built.catalog))
        .map_err(|err| {
            let hint = "pass --no-catalog to check without Emacs";
            io::Error::new(err.kind(), format!("{}: {err}; {hint}", emacs.display()))
        })
}

fn check(check: Check, output: Output) -> io::Result<u8> {
    let (file, root, options) = match check.command {
        Some(CheckCommand::CheckFile {
            file,
            workspace_root,
            options,
        }) => {
            let real = (file != Path::new("-"))
                .then(|| fs::canonicalize(&file))
                .transpose()?;
            let root = check_root(workspace_root.as_deref(), real.as_deref())?;
            (Some((file, real)), root, *options)
        }
        None => {
            let dir = check.dir.expect("directory required by clap");
            if !dir.is_dir() {
                return Err(invalid(format!("expected a directory: {}", dir.display())));
            }
            (None, Some(fs::canonicalize(dir)?), check.options)
        }
    };
    let mut disabled = DiagnosticFilter::default();
    disabled.disable_static(&options.disable).map_err(invalid)?;
    let mut baseline = report::Baseline::load(options.baseline.as_deref())?;
    let user = load_user_config()?;
    let catalog = check_catalog(&options, &user, root.as_deref())?;
    let environment = root.as_deref().map(|root| {
        project::resolve(
            root,
            &project::Inputs {
                user: &user,
                emacs_version: catalog
                    .as_ref()
                    .map(|catalog| catalog.data.version.as_str()),
                trusted: false,
                emacs_load_path: None,
            },
        )
    });
    let mut notes = Vec::new();
    let mut filter = match &environment {
        Some(Environment {
            diagnostics,
            notes: found,
            ..
        }) => {
            notes.extend_from_slice(found);
            diagnostics.clone()
        }
        None => {
            let mut filter = DiagnosticFilter::default();
            filter.apply(&user.diagnostics, &mut notes, "config.toml");
            filter
        }
    };
    filter.merge(&disabled);
    for note in notes {
        eprintln!("elsmith: {}", printable(&note));
    }
    let project = file.is_none();
    let paths = match file {
        Some((path, real)) => vec![(path.clone(), path, real)],
        None => {
            let env = environment.as_ref().unwrap();
            lsp::CheckWorkspace::paths(env)?
                .into_iter()
                .map(|path| {
                    let relative = path.strip_prefix(&env.root).unwrap().to_owned();
                    (relative, path.clone(), Some(path))
                })
                .collect()
        }
    };
    let workspace = lsp::CheckWorkspace::new(environment);
    let mut reports = Vec::new();
    let threshold = options.fail_on.or_else(|| {
        if options.write_baseline.is_some() {
            Some(CheckFailure::Error)
        } else if project || options.baseline.is_some() {
            Some(CheckFailure::Warning)
        } else {
            None
        }
    });
    let mut failed = false;
    for (name, path, real) in paths {
        let name = name
            .to_str()
            .ok_or_else(|| invalid(format!("non-UTF-8 path: {}", path.display())))?;
        let text = read_checked_source(&path)?;
        let uri = real
            .or_else(|| root.as_ref().map(|root| root.join("<stdin>")))
            .and_then(|file| url::Url::from_file_path(file).ok())
            .map_or_else(|| "untitled:check-file".to_owned(), String::from);
        let mut report = json!({
            "File": name,
            "LexicalBinding": elisp_header::lexical_cookie(&text).as_json(),
            "Lines": text.lines().count(),
            "Bytes": text.len(),
        });
        let source =
            (options.baseline.is_some() || options.write_baseline.is_some()).then(|| text.clone());
        let mut diagnostics = workspace.check_source(text, &uri, catalog.as_ref(), &filter);
        if let Some(source) = source {
            baseline.apply(
                name,
                &source,
                &mut diagnostics,
                options.write_baseline.is_some(),
            );
        }
        report["Diagnostics"] = Value::Array(diagnostics);
        failed |= threshold.is_some_and(|t| t.matches(&report["Diagnostics"]));
        reports.push(report);
    }
    if let Some(path) = options.write_baseline {
        baseline.save(&path)?;
    }
    match output {
        Output::Sarif => display(Output::Json, report::sarif(&reports))?,
        Output::Json if project => display(output, json!({"Files": reports}))?,
        _ => {
            for report in reports {
                display(output, report)?;
            }
        }
    }
    Ok(u8::from(failed))
}

fn summary(catalog: &Catalog, cache: &Path) -> Value {
    let count = |kind: &str| {
        catalog
            .data
            .functions
            .iter()
            .filter(|function| function.kind == kind)
            .count()
    };
    json!({
        "Emacs": catalog.emacs,
        "Version": catalog.data.version,
        "CacheFile": catalog.cache_file,
        "StdlibDirectory": catalog.stdlib_dir(cache),
        "Functions": catalog.data.functions.len(),
        "Subrs": count("subr"),
        "SpecialForms": count("special-form"),
        "Macros": count("macro"),
        "Autoloads": catalog.data.functions.iter().filter(|function| function.autoload).count(),
        "Variables": catalog.data.variables.len(),
        "Features": catalog.data.features.len(),
        "Libraries": catalog.libraries().count(),
    })
}

fn load_user_config() -> io::Result<UserConfig> {
    let dir = match trust::config_dir() {
        Ok(dir) => dir,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(UserConfig::default()),
        Err(err) => return Err(err),
    };
    UserConfig::load(&dir).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
}

/// The directories whose Emacs is never taken from PATH: the checked workspace, the current
/// directory and the workspaces above it.
fn excluded_roots(root: Option<&Path>) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = root.map(Path::to_owned).into_iter().collect();
    if let Ok(current) = env::current_dir().and_then(fs::canonicalize) {
        roots.extend(project::workspace_ancestors(&current).map(Path::to_owned));
        if !trust::is_broad(&current) {
            roots.push(current);
        }
    }
    roots
}

fn locate(emacs: Option<&Path>) -> io::Result<PathBuf> {
    let configured = if emacs.is_some() {
        None
    } else {
        load_user_config()?.emacs_path
    };
    catalog::locate_emacs(emacs, configured.as_deref(), &excluded_roots(None))
}

fn catalog_command(command: CatalogCommand) -> io::Result<Value> {
    let cache = catalog::cache_dir()?;
    match command {
        CatalogCommand::BuildCatalog { emacs, force } => {
            let emacs = locate(emacs.as_deref())?;
            let built = Catalog::load_or_build(&emacs, &cache, force)?;
            let mut value = summary(&built.catalog, &cache);
            value["Cached"] = json!(built.cached);
            value["DurationMs"] = json!(built.duration.as_millis() as u64);
            Ok(value)
        }
        CatalogCommand::ShowCatalog { emacs } => {
            let emacs = locate(emacs.as_deref())?;
            let catalog = Catalog::cached(&emacs, &cache)?.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!(
                        "No catalog for {}; run `elsmith catalog build-catalog`",
                        emacs.display()
                    ),
                )
            })?;
            Ok(summary(&catalog, &cache))
        }
    }
}

/// `text` with its control characters escaped, so that a file cannot drive the terminal.
fn printable(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_control() {
            out.extend(c.escape_default());
        } else {
            out.push(c);
        }
    }
    out
}

fn scalar(value: &Value) -> String {
    value.as_str().map_or_else(|| value.to_string(), printable)
}

/// The one-based form of a zero-based LSP coordinate.
fn one_based(value: &Value) -> String {
    (value.as_u64().unwrap_or_default() + 1).to_string()
}

fn write_table(out: &mut impl Write, header: &[&str], rows: &[Vec<String>]) -> io::Result<()> {
    let columns = &header[..header.len() - 1];
    let widths: Vec<usize> = columns
        .iter()
        .enumerate()
        .map(|(i, name)| {
            rows.iter()
                .map(|row| row[i].width())
                .fold(name.width(), usize::max)
        })
        .collect();
    let mut line = |cells: &[String], fill: &str, separator: &str| {
        let (last, cells) = cells.split_last().expect("a row has cells");
        for (cell, width) in cells.iter().zip(&widths) {
            write!(
                out,
                "{cell}{}{separator}",
                fill.repeat(width - cell.width())
            )?;
        }
        writeln!(out, "{last}")
    };
    let names: Vec<String> = header.iter().map(|&name| name.to_owned()).collect();
    let rule: Vec<String> = header.iter().map(|name| "-".repeat(name.width())).collect();
    line(&names, " ", " | ")?;
    line(&rule, "-", "-+-")?;
    for row in rows {
        line(row, " ", " | ")?;
    }
    Ok(())
}

fn display(output: Output, value: Value) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    if matches!(output, Output::Json) {
        return writeln!(stdout, "{}", serde_json::to_string_pretty(&value)?);
    }
    let fields = value.as_object().expect("CLI output is an object");
    let summary: Vec<Vec<String>> = fields
        .iter()
        .map(|(key, value)| {
            let text = value
                .as_array()
                .map_or_else(|| scalar(value), |items| items.len().to_string());
            vec![key.clone(), text]
        })
        .collect();
    let items = |key: &str| value[key].as_array().map_or(&[][..], Vec::as_slice);
    let (diagnostics, roots) = (items("Diagnostics"), items("Roots"));
    if matches!(output, Output::Text) {
        for row in &summary {
            writeln!(stdout, "{}\t{}", row[0], row[1])?;
        }
        for root in roots {
            writeln!(stdout, "{}", scalar(root))?;
        }
        for item in diagnostics {
            writeln!(
                stdout,
                "{}:{}:{}: {}: {} [{}]",
                scalar(&value["File"]),
                one_based(&item["Line"]),
                one_based(&item["Character"]),
                scalar(&item["Severity"]),
                scalar(&item["Message"]),
                scalar(&item["Code"]),
            )?;
        }
        return Ok(());
    }
    write_table(&mut stdout, &["Field", "Value"], &summary)?;
    if !roots.is_empty() {
        writeln!(stdout)?;
        let rows: Vec<_> = roots.iter().map(|root| vec![scalar(root)]).collect();
        write_table(&mut stdout, &["Root"], &rows)?;
    }
    if !diagnostics.is_empty() {
        writeln!(stdout)?;
        let rows: Vec<_> = diagnostics
            .iter()
            .map(|item| {
                vec![
                    one_based(&item["Line"]),
                    one_based(&item["Character"]),
                    scalar(&item["Severity"]),
                    scalar(&item["Code"]),
                    scalar(&item["Message"]),
                ]
            })
            .collect();
        let header = ["Line", "Column", "Severity", "Code", "Message"];
        write_table(&mut stdout, &header, &rows)?;
    }
    Ok(())
}

fn parse() -> Result<Cli, clap::Error> {
    let mut args: Vec<OsString> = env::args_os().collect();
    let result = Cli::try_parse_from(&args);
    if args.last().is_some_and(|arg| arg == "help") {
        let help = match &result {
            // A positional directory also accepts the trailing help token.
            Ok(Cli {
                command: Command::Check(check),
                ..
            }) => check.dir.as_deref() == Some(Path::new("help")),
            Err(err) => matches!(
                err.kind(),
                ErrorKind::InvalidSubcommand | ErrorKind::UnknownArgument
            ),
            _ => false,
        };
        if help {
            *args.last_mut().unwrap() = "--help".into();
            return Cli::try_parse_from(args);
        }
    }
    result
}

fn classify_cli_error(error: io::Error) -> (u8, io::Error) {
    match error.kind() {
        io::ErrorKind::InvalidInput | io::ErrorKind::NotFound | io::ErrorKind::InvalidData => {
            (254, error)
        }
        _ => (255, error),
    }
}

fn run(cli: Cli) -> Result<u8, (u8, io::Error)> {
    if matches!(cli.output, Output::Sarif) && !matches!(cli.command, Command::Check(_)) {
        return Err(classify_cli_error(invalid("SARIF requires check".into())));
    }
    let value = match cli.command {
        Command::Server(Server::RunServer {
            emacs,
            log_file,
            disable,
        }) => {
            let mut disabled = DiagnosticFilter::default();
            disabled
                .disable_strict(&disable)
                .map_err(|message| (254, io::Error::new(io::ErrorKind::InvalidInput, message)))?;
            let mut log: Box<dyn Write> = match log_file {
                Some(path) => Box::new(
                    OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(path)
                        .map_err(|err| (255, err))?,
                ),
                None if cli.debug => Box::new(io::stderr()),
                None => Box::new(io::sink()),
            };
            let result = lsp::run(
                io::BufReader::new(io::stdin()),
                io::stdout().lock(),
                &mut log,
                lsp::Options { emacs, disabled },
            )
            .map_err(|err| (255, err))?;
            return Ok(result as u8);
        }
        Command::Check(args) => return check(args, cli.output).map_err(classify_cli_error),
        Command::Catalog(command) => catalog_command(command).map_err(classify_cli_error)?,
        Command::Trust(action) => {
            let dir = trust::config_dir().map_err(classify_cli_error)?;
            let allowlist = match action {
                Trust::ListRoots => trust::Allowlist::load(&dir),
                Trust::AddRoot { path, force: false } => trust::Allowlist::add(&dir, &path),
                Trust::AddRoot { path, force: true } => trust::Allowlist::add_forced(&dir, &path),
                Trust::RemoveRoot { path } => trust::Allowlist::remove(&dir, &path),
            }
            .map_err(classify_cli_error)?;
            json!({"Roots": allowlist.roots()})
        }
    };
    display(cli.output, value).map_err(|err| (255, err))?;
    Ok(0)
}

fn main() -> ExitCode {
    let mut args = env::args_os().skip(1);
    if args.next().as_deref() == Some(std::ffi::OsStr::new("--elsmith-oracle")) {
        let result = args.next().zip(args.next()).and_then(|(emacs, parent)| {
            elsmith::oracle::supervise(&emacs, parent.to_str()?.parse().ok()?).ok()
        });
        return ExitCode::from(u8::from(result != Some(true)));
    }
    let cli = match parse() {
        Ok(cli) => cli,
        Err(err) => {
            let code = match err.kind() {
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion => 0,
                _ => 252,
            };
            let _ = err.print();
            return ExitCode::from(code);
        }
    };
    match run(cli) {
        Ok(code) => ExitCode::from(code),
        Err((code, err)) => {
            eprintln!("elsmith: {err}");
            ExitCode::from(code)
        }
    }
}
