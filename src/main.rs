use std::{env, io, path::Path, process::ExitCode};

mod app;
mod colorscheme;
mod files;
mod images;
mod logging;
mod lua;
mod markdown;
mod mermaid;
mod net;
mod pdf;
mod process;
mod session;
mod terminal;
mod ui;
#[allow(
    dead_code,
    reason = "the diff view will connect the VCS adapter in a later change"
)]
mod vcs;
#[cfg(windows)]
#[path = "process/windows.rs"]
mod windows_job;

fn main() -> ExitCode {
    #[cfg(windows)]
    if let Some(status) = pdf::text::worker_entry() {
        return status;
    }
    logging::init();
    logging::emit(
        logging::Level::Debug,
        "tvi.start",
        serde_json::json!({"version": env!("CARGO_PKG_VERSION")}),
    );
    let status = match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("tvi: {error}");
            ExitCode::FAILURE
        }
    };
    logging::shutdown();
    status
}

fn run() -> io::Result<()> {
    let mut args = env::args_os().skip(1);
    let file = args
        .next()
        .filter(|_| args.next().is_none())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "usage: tvi <file> (exactly one path required)",
            )
        })?;
    let path = Path::new(&file);
    if file.to_str().is_none() {
        session::log_document_failure(path, "startup", "path", "invalid_utf8", None);
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "file path is not valid UTF-8",
        ));
    }
    if pdf::is_pdf(path) {
        return session::start_pdf(file.into());
    }
    session::run(session::read_document(path)?)
}
