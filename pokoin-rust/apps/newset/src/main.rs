//! The new-set pipeline CLI. All logic lives in `newset`, so the tests can
//! call it; this file only turns argv into an exit status.

use newset::args;

#[tokio::main]
async fn main() {
    let command = match args::parse(std::env::args().skip(1).collect()) {
        Ok(command) => command,
        Err(error) => {
            eprintln!("pokoin-newset: {error}");
            eprint!("{}", args::USAGE);
            std::process::exit(2);
        }
    };
    let code = match newset::run(&command).await {
        Ok(code) => code,
        Err(error) => {
            eprintln!("pokoin-newset: {error}");
            1
        }
    };
    std::process::exit(code);
}
