use clap::Parser;
use stud::{cli::Cli, commands};

fn main() {
    let cli = Cli::parse();
    if let Err(error) = commands::dispatch(&cli) {
        if cli.json {
            println!("{}", serde_json::json!({"error": error.to_string()}));
        } else {
            eprintln!("stud: {error}");
        }
        std::process::exit(1);
    }
}
