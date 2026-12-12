//! The catalogue-fix CLI. All logic lives in `catalogue_fix`, so the tests can call
//! it; this file only turns argv into an exit status.

use catalogue_fix::args;

#[tokio::main]
async fn main() {
    let command = match args::parse(std::env::args().skip(1).collect()) {
        Ok(command) => command,
        Err(error) => {
            eprintln!("{}: {error}", args::NAME);
            eprint!("{}", args::USAGE);
            std::process::exit(1);
        }
    };
    let code = match catalogue_fix::run(&command).await {
        Ok(code) => code,
        Err(error) => {
            eprintln!("{}: {error}", args::NAME);
            1
        }
    };
    std::process::exit(code);
}
