//! Núcleo de `vidrestore-rs`: restauración de videos de baja calidad.
//!
//! El núcleo no depende de bibliotecas gráficas, de modo que puede compilarse
//! sin la feature `gui` (modo headless, por ejemplo en Android ARM64).

pub mod ai;
pub mod audio;
pub mod chunker;
pub mod cli;
pub mod encoder;
pub mod filters;
pub mod folders;
pub mod fonts;
#[cfg(feature = "gui")]
pub mod gui;
pub mod pipeline;
pub mod resume;
pub mod sidecar;
pub mod tools;
pub mod tracks;

/// Indica si el binario se compiló con la interfaz gráfica.
pub const GUI_HABILITADA: bool = cfg!(feature = "gui");
