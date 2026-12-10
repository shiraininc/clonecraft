//! CloneCraft command line: the wiring that turns the crates into a tool.
//!
//!   clonecraft record   <har...>            capture -> contract
//!   clonecraft mirror   --url --authorize   crawl an authorized site -> mirror dir
//!   clonecraft serve    [contract]          replay API + static mirror on loopback
//!   clonecraft snapshot <db>                verified SQLite snapshot with row counts
//!   clonecraft watch    --har --db          live loop: watch, diff, apply, verify
//!   clonecraft diff     <old> <new>         structural contract comparison
//!   clonecraft mask     <contract>          strip secrets under masking rules
//!   clonecraft status   [contract]          what does the clone know right now

mod commands;

use std::collections::HashMap;
use std::collections::HashSet;

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Unix tools die silently on a closed stdout (SIGPIPE); Rust ignores the
/// signal by default, which turns `clonecraft --help | head` into a panic with
/// a backtrace note. Restore the default disposition so a closed pipe behaves
/// the way every other command line tool does.
#[cfg(unix)]
fn reset_sigpipe() {
    extern "C" {
        fn signal(signum: i32, handler: usize) -> usize;
    }
    const SIGPIPE: i32 = 13;
    const SIG_DFL: usize = 0;
    unsafe { signal(SIGPIPE, SIG_DFL) };
}

#[cfg(not(unix))]
fn reset_sigpipe() {}

fn usage() -> String {
    format!(
        "clonecraft {VERSION} - live cloning of authorized systems\n\n\
USAGE:\n  \
clonecraft record <capture.har> [--more har2.har ...] [--out contract.json] [--site host]\n  \
clonecraft mirror --url URL --out DIR --authorize HOST [--max-pages N] [--max-depth N]\n                    [--max-mb N] [--delay-ms N] [--ignore-robots]\n  \
clonecraft serve [contract.json] [--port N] [--mirror-dir DIR]\n  \
clonecraft snapshot <file.db> [--out-dir DIR]\n  \
clonecraft watch [contract.json] --har capture.har [--har more.har ...]\n                   [--db file.db ...] [--interval N] [--review] [--state p] [--log p]\n  \
clonecraft diff <old-contract.json> <new-contract.json>\n  \
clonecraft mask <contract.json> --rules rules.json [--out masked.json] [--in-place]\n  \
clonecraft status [contract.json] [--log drift.jsonl]\n  \
clonecraft --help | --version\n\n\
SAFETY: servers bind to 127.0.0.1 only, every answer is marked with\n\
x-clonecraft-source, and mirroring requires --authorize <host> naming the\n\
system you own or are authorized to test.\n"
    )
}

/// Parsed command line: `--key value` options (repeatable), `--flag`
/// booleans, and positionals.
pub struct Args {
    pub positional: Vec<String>,
    options: HashMap<String, Vec<String>>,
    pub flags: HashSet<String>,
}

impl Args {
    pub fn opt(&self, name: &str) -> Option<&str> {
        self.options.get(name)?.last().map(String::as_str)
    }

    /// All values given for a repeatable option (`--har a --har b`).
    pub fn all(&self, name: &str) -> Vec<String> {
        self.options.get(name).cloned().unwrap_or_default()
    }

    pub fn flag(&self, name: &str) -> bool {
        self.flags.contains(name)
    }

    pub fn value_or(&self, name: &str, default: &str) -> String {
        self.opt(name).unwrap_or(default).to_string()
    }

    pub fn number_or<E: std::str::FromStr>(&self, name: &str, default: E) -> E {
        self.opt(name).and_then(|v| v.parse().ok()).unwrap_or(default)
    }
}

fn parse_args(mut raw: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut args =
        Args { positional: Vec::new(), options: HashMap::new(), flags: HashSet::new() };
    while let Some(token) = raw.next() {
        if let Some(rest) = token.strip_prefix("--") {
            if let Some((name, value)) = rest.split_once('=') {
                args.options.entry(name.to_string()).or_default().push(value.to_string());
            } else if let Some(value) = raw.next() {
                if value.starts_with("--") {
                    // `--flag --other-flag`: both are flags, nothing consumed.
                    args.flags.insert(rest.to_string());
                    args.flags.insert(value.trim_start_matches("--").to_string());
                } else {
                    args.options.entry(rest.to_string()).or_default().push(value);
                }
            } else {
                args.flags.insert(rest.to_string());
            }
        } else {
            args.positional.push(token);
        }
    }
    Ok(args)
}

fn main() {
    reset_sigpipe();
    let raw: Vec<String> = std::env::args().skip(1).collect();
    if raw.iter().any(|a| a == "--help" || a == "-h") {
        println!("{}", usage());
        return;
    }
    if raw.iter().any(|a| a == "--version") {
        println!("clonecraft {VERSION}");
        return;
    }
    let Some(command) = raw.first().cloned() else {
        eprintln!("{}", usage());
        std::process::exit(2);
    };
    let args = match parse_args(raw.into_iter().skip(1)) {
        Ok(args) => args,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(2);
        }
    };
    let result = match command.as_str() {
        "record" => commands::record(&args),
        "mirror" => commands::mirror(&args),
        "serve" => commands::serve(&args),
        "snapshot" => commands::snapshot(&args),
        "watch" => commands::watch(&args),
        "diff" => commands::diff(&args),
        "mask" => commands::mask(&args),
        "status" => commands::status(&args),
        other => Err(format!("unknown command {other:?}\n\n{}", usage())),
    };
    if let Err(message) = result {
        eprintln!("error: {message}");
        std::process::exit(2);
    }
}
