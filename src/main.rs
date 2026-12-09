use std::io::Read;

use clap::Parser;

use parry::cli::{self, Cli, Command};
use parry::core::store::{log_error, store_root};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let is_hook = args.get(1).map(|s| s == "hook").unwrap_or(false);

    if is_hook {
        run_hook_path(&args);
        std::process::exit(0);
    }

    let cli = Cli::parse();
    match cli::run(cli) {
        Ok(()) => std::process::exit(0),
        Err(e) => {
            eprintln!("error: {:#}", e);
            std::process::exit(1);
        }
    }
}

fn run_hook_path(args: &[String]) {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut stdin_text = String::new();
        let _ = std::io::stdin().read_to_string(&mut stdin_text);

        let parsed = Cli::try_parse_from(args.iter());
        match parsed {
            Ok(Cli {
                command: Command::Hook { agent, event },
            }) => {
                cli::run_hook(&agent, &event, &stdin_text);
            }
            Ok(_) => {
                log_error(&store_root(), "hook: unexpected command");
            }
            Err(e) => {
                log_error(&store_root(), &format!("hook: bad arguments: {}", e));
            }
        }
    }));
    if result.is_err() {
        log_error(&store_root(), "hook: panic in main");
    }
}
