fn main() {
    if let Err(error) = nodget::cli::run() {
        std::process::exit(nodget::report_error(&error));
    }
}
