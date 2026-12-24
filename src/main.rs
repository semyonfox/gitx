fn main() {
    if let Err(error) = gitx::cli::run() {
        std::process::exit(gitx::report_error(&error));
    }
}
