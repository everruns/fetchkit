//! `fetchkit`: the long name of the `fk` command. Same program; kept so the
//! product name works as a command too. Usage text follows argv[0].

#[tokio::main]
async fn main() {
    let code = fetchkit_cli::run(std::env::args_os(), &fetchkit_cli::NativeHost).await;
    std::process::exit(code);
}
