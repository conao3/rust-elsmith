use std::env;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::error::ErrorKind;
use clap::{Parser, Subcommand, ValueEnum};
use elsmith::{elisp_header, lsp, trust};
use serde_json::{Value, json};

#[derive(Parser)]
#[command(
    version,
    about,
    propagate_version = true,
    disable_help_subcommand = true
)]
struct Cli {
    #[arg(long, global = true, value_enum, default_value_t = Output::Json)]
    output: Output,
    #[arg(long, global = true)]
    debug: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Clone, Copy, ValueEnum)]
enum Output {
    Json,
    Text,
    Table,
}

#[derive(Subcommand)]
enum Command {
    #[command(subcommand)]
    Server(Server),
    #[command(subcommand)]
    Check(Check),
    #[command(subcommand)]
    Trust(Trust),
}

#[derive(Subcommand)]
#[command(disable_help_subcommand = true)]
enum Server {
    RunServer {
        #[arg(long, value_name = "PATH")]
        emacs: Option<PathBuf>,
        #[arg(long, value_name = "PATH")]
        log_file: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
#[command(disable_help_subcommand = true)]
enum Check {
    CheckFile {
        #[arg(long, value_name = "PATH")]
        file: PathBuf,
        #[arg(long, value_name = "PATH")]
        emacs: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
#[command(disable_help_subcommand = true)]
enum Trust {
    ListRoots,
    AddRoot {
        #[arg(long, value_name = "DIR")]
        path: PathBuf,
    },
    RemoveRoot {
        #[arg(long, value_name = "DIR")]
        path: PathBuf,
    },
}

fn check_file(path: &Path) -> io::Result<Value> {
    let text = fs::read_to_string(path)?;
    Ok(json!({
        "File": path.to_string_lossy(),
        "LexicalBinding": elisp_header::lexical_cookie(&text).as_json(),
        "Lines": text.lines().count(),
        "Bytes": text.len(),
        "Diagnostics": [],
    }))
}

fn display(output: Output, value: Value) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    match output {
        Output::Json => writeln!(stdout, "{}", serde_json::to_string_pretty(&value)?),
        Output::Text | Output::Table => {
            let fields = value.as_object().expect("CLI output is an object");
            let width = fields.keys().map(String::len).max().unwrap_or(0);
            if matches!(output, Output::Table) {
                writeln!(stdout, "{:<width$} | Value", "Field")?;
                writeln!(stdout, "{}-+------", "-".repeat(width))?;
            }
            for (key, value) in fields {
                let text = value
                    .as_str()
                    .map_or_else(|| value.to_string(), str::to_owned);
                if matches!(output, Output::Table) {
                    writeln!(stdout, "{key:<width$} | {text}")?;
                } else {
                    writeln!(stdout, "{key}\t{text}")?;
                }
            }
            Ok(())
        }
    }
}

fn parse() -> Result<Cli, clap::Error> {
    let mut args: Vec<OsString> = env::args_os().collect();
    match Cli::try_parse_from(&args) {
        Err(err)
            if matches!(
                err.kind(),
                ErrorKind::InvalidSubcommand | ErrorKind::UnknownArgument
            ) && args.last().is_some_and(|arg| arg == "help") =>
        {
            *args.last_mut().expect("a trailing help token was checked") = "--help".into();
            Cli::try_parse_from(args)
        }
        result => result,
    }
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
    let value = match cli.command {
        Command::Server(Server::RunServer { emacs, log_file }) => {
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
            if cli.debug && emacs.is_some() {
                let _ = writeln!(log, "This milestone runs without Emacs");
            }
            let result = lsp::run(io::stdin().lock(), io::stdout().lock(), &mut log)
                .map_err(|err| (255, err))?;
            return Ok(result as u8);
        }
        Command::Check(Check::CheckFile { file, emacs }) => {
            if cli.debug && emacs.is_some() {
                eprintln!("This milestone runs without Emacs");
            }
            check_file(&file).map_err(classify_cli_error)?
        }
        Command::Trust(action) => {
            let dir = trust::config_dir().map_err(|err| (255, err))?;
            let allowlist = match action {
                Trust::ListRoots => trust::Allowlist::load(&dir),
                Trust::AddRoot { path } => trust::Allowlist::add(&dir, &path),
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
