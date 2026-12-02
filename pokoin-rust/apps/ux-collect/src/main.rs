//! One UTC day of visitor data into a folder. See `ux_collect::run`.

#[tokio::main]
async fn main() {
    let code = match ux_collect::run().await {
        Ok(code) => code,
        Err(error) => {
            eprintln!("pokoin-ux-collect: {error}");
            1
        }
    };
    std::process::exit(code);
}
