use std::process::ExitCode;

fn main() -> ExitCode {
    // Sin argumentos se abre la ventana; con ellos, la línea de órdenes.
    #[cfg(feature = "gui")]
    if std::env::args_os().len() <= 1 {
        return exit_code(vidrestore::gui::run().map(|()| ExitCode::SUCCESS));
    }
    exit_code(vidrestore::cli::run())
}

/// Muestra el error, si lo hay.
fn exit_code(result: anyhow::Result<ExitCode>) -> ExitCode {
    result.unwrap_or_else(|error| {
        eprintln!("error: {error:#}");
        ExitCode::FAILURE
    })
}
