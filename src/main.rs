use clap::Parser;

/// Restaurador de videos de baja calidad.
#[derive(Parser)]
#[command(name = "vidrestore-rs", version, about)]
struct Cli {}

fn main() -> anyhow::Result<()> {
    let Cli {} = Cli::parse();

    let gui = if vidrestore::GUI_HABILITADA {
        "incluida"
    } else {
        "no incluida"
    };
    println!("vidrestore-rs {} (GUI {gui})", env!("CARGO_PKG_VERSION"));

    Ok(())
}
