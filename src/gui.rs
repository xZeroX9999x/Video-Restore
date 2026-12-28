//! Interfaz gráfica: soltar o abrir vídeos, elegir opciones y seguir el avance.
//!
//! El estado y su lógica ([`Model`]) no dependen de la ventana: la restauración
//! se inyecta y corre en un hilo de trabajo que informa por un canal. El hilo de
//! la interfaz solo consulta el canal sin bloquearse.

use std::any::Any;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use eframe::egui;

use crate::cli::{format_eta, resumed_message};
use crate::encoder::Codec;
use crate::filters::{Preset, Upscale};
use crate::pipeline::{self, Event, Options, Progress, SavedJob};
use crate::sidecar::VIDEO_EXTENSIONS;
use crate::tools::Toolbox;
use crate::tracks::Container;

/// Título de la ventana.
const TITLE: &str = "vidrestore-rs";

/// Cada cuánto se repinta durante un trabajo, para el tiempo transcurrido.
const TICK: Duration = Duration::from_millis(500);

/// Función que restaura un vídeo.
type Restore = Arc<
    dyn Fn(&Options, &AtomicBool, &mut dyn FnMut(Event)) -> anyhow::Result<PathBuf> + Send + Sync,
>;

/// Pide que se repinte la interfaz.
type Wake = Arc<dyn Fn() + Send + Sync>;

/// Abre la ventana y no vuelve hasta que se cierra.
///
/// # Errores
///
/// Falla si no se puede abrir la ventana, por ejemplo si no hay pantalla.
pub fn run() -> anyhow::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(TITLE)
            .with_inner_size([560.0, 620.0])
            .with_min_inner_size([460.0, 520.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native(
        TITLE,
        options,
        Box::new(|cc| {
            // Solo con la ventana ya creada: antes, un error debe poder verse.
            #[cfg(windows)]
            release_own_console();
            Ok(Box::new(App::new(&cc.egui_ctx)))
        }),
    )
    .map_err(|error| {
        anyhow::anyhow!(
            "no se pudo abrir la ventana: {error}. \
             Usa la línea de órdenes: vidrestore-rs --help"
        )
    })
}

/// Suelta la consola si es solo de este proceso (se abrió con doble clic).
#[cfg(windows)]
fn release_own_console() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetConsoleProcessList(process_list: *mut u32, process_count: u32) -> u32;
        fn FreeConsole() -> i32;
    }

    let mut processes = [0_u32; 2];
    // SAFETY: `processes` es un búfer válido del tamaño que se indica, y
    // `FreeConsole` no tiene requisitos. Con un solo proceso en la consola, no
    // se le quita a nadie más.
    unsafe {
        if GetConsoleProcessList(processes.as_mut_ptr(), 2) == 1 {
            FreeConsole();
        }
    }
}

/// Restauración real, con los binarios detectados en el hilo de trabajo.
fn restore_video(
    options: &Options,
    cancel: &AtomicBool,
    on_event: &mut dyn FnMut(Event),
) -> anyhow::Result<PathBuf> {
    let toolbox = Toolbox::detect()
        .context(r"ejecuta scripts\setup_bins.ps1 -Download para descargar los binarios")?;
    pipeline::run(&toolbox, options, cancel, on_event)
}

/// Aplicación de `eframe`.
struct App {
    model: Model,
}

impl App {
    fn new(ctx: &egui::Context) -> Self {
        let ctx = ctx.clone();
        Self {
            model: Model::new(
                Arc::new(restore_video),
                Arc::new(move || ctx.request_repaint()),
            ),
        }
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.model.poll();
        if self.model.is_running() {
            ctx.request_repaint_after(TICK);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        draw(&mut self.model, ui);
        if std::mem::take(&mut self.model.open_requested) {
            // Se crea aquí, que es donde está la ventana; con ella como padre,
            // el diálogo queda por encima.
            let dialog = rfd::FileDialog::new()
                .set_title("Elige los vídeos")
                .add_filter("Vídeos", &VIDEO_EXTENSIONS)
                .add_filter("Todos los archivos", &["*"])
                .set_parent(&*frame);
            self.model.pick(move || dialog.pick_files());
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.model.shutdown();
    }
}

/// Situación de un vídeo de la cola.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Status {
    Waiting,
    Processing,
    /// Ruta del archivo creado.
    Done(PathBuf),
    /// Mensaje de error.
    Failed(String),
    Cancelled,
}

impl Status {
    fn is_pending(&self) -> bool {
        matches!(self, Status::Waiting | Status::Processing)
    }
}

/// Vídeo de la cola.
#[derive(Debug)]
struct Item {
    /// Identificador estable, también para los controles.
    id: u64,
    path: PathBuf,
    status: Status,
    /// Opciones con las que se procesó, para reanudar con las mismas.
    options: Option<Options>,
    /// Trabajo que quedó guardado tras un error o una cancelación.
    saved: Option<SavedJob>,
}

/// Opciones elegidas en la ventana.
#[derive(Debug, Clone, Copy)]
struct Settings {
    preset: Preset,
    upscale: Upscale,
    double_fps: bool,
    codec: Codec,
    container: Container,
    use_ai: bool,
}

impl Default for Settings {
    fn default() -> Self {
        let options = Options::new(PathBuf::new());
        Self {
            preset: options.preset,
            upscale: options.upscale,
            double_fps: options.double_fps,
            codec: options.codec,
            container: options.container,
            use_ai: options.use_ai,
        }
    }
}

impl Settings {
    fn options(self, input: &Path) -> Options {
        Options {
            preset: self.preset,
            upscale: self.upscale,
            double_fps: self.double_fps && self.use_ai,
            codec: self.codec,
            container: self.container,
            use_ai: self.use_ai,
            ..Options::new(input)
        }
    }
}

/// Mensaje del hilo de trabajo.
enum Message {
    Event(Event),
    Finished(anyhow::Result<PathBuf>, Option<SavedJob>),
}

/// Trabajo en curso.
struct Job {
    /// Vídeo de la cola que se procesa.
    id: u64,
    cancel: Arc<AtomicBool>,
    messages: Receiver<Message>,
    handle: JoinHandle<()>,
    started: Instant,
}

/// Repinta al soltarse, también si el hilo termina por un pánico.
struct WakeOnDrop(Wake);

impl Drop for WakeOnDrop {
    fn drop(&mut self) {
        (self.0)();
    }
}

/// Estado de la interfaz.
struct Model {
    queue: Vec<Item>,
    next_id: u64,
    settings: Settings,
    job: Option<Job>,
    /// Se pidió cancelar y el trabajo aún no ha terminado.
    cancelling: bool,
    /// Resumen del último análisis.
    summary: Option<String>,
    progress: Option<Progress>,
    /// Avisos desde el último «Iniciar».
    warnings: Vec<String>,
    /// Selector de archivos abierto: por aquí llega lo elegido.
    picker: Option<Receiver<Vec<PathBuf>>>,
    /// Se pulsó «Abrir archivo»; lo atiende [`App`], que tiene la ventana.
    open_requested: bool,
    restore: Restore,
    wake: Wake,
}

impl Model {
    fn new(restore: Restore, wake: Wake) -> Self {
        Self {
            queue: Vec::new(),
            next_id: 0,
            settings: Settings::default(),
            job: None,
            cancelling: false,
            summary: None,
            progress: None,
            warnings: Vec::new(),
            picker: None,
            open_requested: false,
            restore,
            wake,
        }
    }

    fn is_running(&self) -> bool {
        self.job.is_some()
    }

    fn has_waiting(&self) -> bool {
        self.queue.iter().any(|item| item.status == Status::Waiting)
    }

    fn has_finished(&self) -> bool {
        self.queue.iter().any(|item| !item.status.is_pending())
    }

    fn is_picking(&self) -> bool {
        self.picker.is_some()
    }

    /// Ejecuta `choose` en otro hilo, para no congelar la interfaz, salvo que
    /// ya haya un selector abierto.
    fn pick(&mut self, choose: impl FnOnce() -> Option<Vec<PathBuf>> + Send + 'static) {
        if self.is_picking() {
            return;
        }
        let (sender, chosen) = mpsc::channel();
        let wake = Arc::clone(&self.wake);
        let spawned = thread::Builder::new()
            .name("selector".to_string())
            .spawn(move || {
                // Declarado antes que `channel`: se suelta después, y la
                // interfaz despierta con el canal ya cerrado.
                let _wake_at_end = WakeOnDrop(wake);
                let channel = sender;
                // Sin receptor ya no hay a quién informar.
                let _ = channel.send(choose().unwrap_or_default());
            });

        match spawned {
            Ok(_) => self.picker = Some(chosen),
            Err(error) => self
                .warnings
                .push(format!("no se pudo abrir el selector de archivos: {error}")),
        }
    }

    /// Añade a la cola lo elegido en el selector, sin bloquearse.
    fn poll_picker(&mut self) {
        let Some(picker) = &self.picker else {
            return;
        };
        match picker.try_recv() {
            Ok(paths) => {
                self.picker = None;
                for path in paths {
                    self.add(path);
                }
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                // Canal cerrado sin respuesta: el hilo sufrió un pánico.
                self.picker = None;
                self.warnings
                    .push("no se pudo abrir el selector de archivos".to_string());
            }
        }
    }

    /// Añade `path` a la cola, salvo que sea una carpeta o ya esté pendiente.
    fn add(&mut self, path: PathBuf) {
        let duplicate = self
            .queue
            .iter()
            .any(|item| item.status.is_pending() && item.path == path);
        if duplicate || path.is_dir() {
            return;
        }
        self.queue.push(Item {
            id: self.next_id,
            path,
            status: Status::Waiting,
            options: None,
            saved: None,
        });
        self.next_id += 1;
    }

    /// Quita un vídeo que esté en espera.
    fn remove(&mut self, id: u64) {
        self.queue
            .retain(|item| item.id != id || item.status != Status::Waiting);
    }

    fn clear_finished(&mut self) {
        self.queue.retain(|item| item.status.is_pending());
    }

    /// Indica si `path` ya está en espera o procesándose.
    fn is_queued(&self, path: &Path) -> bool {
        self.queue
            .iter()
            .any(|item| item.status.is_pending() && item.path == path)
    }

    /// Devuelve a la cola un vídeo fallido o cancelado. Con trabajo guardado
    /// conserva sus opciones; sin él, usará las que haya al empezar.
    fn requeue(&mut self, id: u64) {
        let Some(index) = self.queue.iter().position(|item| item.id == id) else {
            return;
        };
        if self.is_queued(&self.queue[index].path) {
            return;
        }
        let item = &mut self.queue[index];
        if matches!(item.status, Status::Failed(_) | Status::Cancelled) {
            if item.saved.take().is_none() {
                item.options = None;
            }
            item.status = Status::Waiting;
        }
    }

    /// Borra el trabajo guardado de un vídeo.
    fn discard(&mut self, id: u64) {
        let Some(options) = self
            .queue
            .iter()
            .find(|item| item.id == id)
            .and_then(|item| item.options.clone())
        else {
            return;
        };
        match pipeline::discard_job(&options) {
            Ok(()) => self.set_saved(&options, None),
            Err(error) => self.warnings.push(format!(
                "{}: no se pudo descartar: {error:#}",
                file_name(&options.input)
            )),
        }
    }

    /// Anota lo guardado en los elementos terminados del mismo trabajo.
    fn set_saved(&mut self, options: &Options, saved: Option<SavedJob>) {
        for item in &mut self.queue {
            if !item.status.is_pending() && item.options.as_ref() == Some(options) {
                item.saved = saved;
            }
        }
    }

    /// Empieza a procesar la cola.
    fn start(&mut self) {
        if self.is_running() || !self.has_waiting() {
            return;
        }
        self.warnings.clear();
        self.start_next();
    }

    /// Lanza el primer vídeo en espera, si lo hay.
    fn start_next(&mut self) {
        let settings = self.settings;
        let Some(item) = self
            .queue
            .iter_mut()
            .find(|item| item.status == Status::Waiting)
        else {
            return;
        };
        self.summary = None;
        self.progress = None;

        let options = item
            .options
            .get_or_insert_with(|| settings.options(&item.path))
            .clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let (sender, messages) = mpsc::channel();
        let restore = Arc::clone(&self.restore);
        let wake = Arc::clone(&self.wake);
        let flag = Arc::clone(&cancel);
        let spawned = thread::Builder::new()
            .name("restauracion".to_string())
            .spawn(move || {
                // Declarado antes que `channel`: se suelta después, y la
                // interfaz despierta con el canal ya cerrado.
                let _wake_at_end = WakeOnDrop(Arc::clone(&wake));
                let channel = sender;
                let result = restore(&options, &flag, &mut |event| {
                    // Sin receptor ya no hay a quién informar.
                    let _ = channel.send(Message::Event(event));
                    wake();
                });
                // Aquí y no en la interfaz, que no debe esperar al disco.
                let saved = result
                    .is_err()
                    .then(|| pipeline::saved_job(&options))
                    .flatten();
                let _ = channel.send(Message::Finished(result, saved));
            });

        match spawned {
            Ok(handle) => {
                item.status = Status::Processing;
                self.job = Some(Job {
                    id: item.id,
                    cancel,
                    messages,
                    handle,
                    started: Instant::now(),
                });
            }
            Err(error) => {
                item.status = Status::Failed(format!("no se pudo crear el hilo: {error}"));
            }
        }
    }

    /// Cancela el vídeo en curso y detiene la cola.
    fn cancel(&mut self) {
        if let Some(job) = &self.job {
            job.cancel.store(true, Ordering::Relaxed);
            self.cancelling = true;
        }
    }

    /// Atiende el selector y los mensajes pendientes del hilo de trabajo, sin
    /// bloquearse.
    fn poll(&mut self) {
        self.poll_picker();
        loop {
            let received = match &self.job {
                Some(job) => job.messages.try_recv(),
                None => return,
            };
            match received {
                Ok(Message::Event(event)) => self.on_event(event),
                Ok(Message::Finished(result, saved)) => {
                    let status = match result {
                        Ok(output) => Status::Done(output),
                        Err(error) if pipeline::is_cancelled(&error) => Status::Cancelled,
                        Err(error) => Status::Failed(format!("{error:#}")),
                    };
                    // El hilo ya está terminando: no hace falta esperarlo.
                    if let Some(job) = self.job.take() {
                        self.finish(job.id, status, saved);
                    }
                }
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    // Canal cerrado sin resultado: el hilo sufrió un pánico.
                    if let Some(job) = self.job.take() {
                        let reason = match job.handle.join() {
                            Err(payload) => panic_message(payload.as_ref()),
                            Ok(()) => "terminó sin resultado".to_string(),
                        };
                        let status =
                            Status::Failed(format!("fallo interno de la restauración: {reason}"));
                        let saved = self
                            .queue
                            .iter()
                            .find(|item| item.id == job.id)
                            .and_then(|item| item.options.as_ref())
                            .and_then(pipeline::saved_job);
                        self.finish(job.id, status, saved);
                    }
                }
            }
        }
    }

    /// Anota el resultado y sigue con la cola, salvo si se canceló.
    fn finish(&mut self, id: u64, status: Status, saved: Option<SavedJob>) {
        let mut options = None;
        if let Some(item) = self.queue.iter_mut().find(|item| item.id == id) {
            item.status = status;
            options = item.options.clone();
        }
        if let Some(options) = options {
            self.set_saved(&options, saved);
        }
        self.progress = None;
        if self.cancelling {
            self.cancelling = false;
        } else {
            self.start_next();
        }
    }

    fn on_event(&mut self, event: Event) {
        match event {
            Event::Started {
                input_size,
                output_size,
                fps,
                chunks,
                encoder,
                sr_model,
                interpolation,
            } => {
                self.summary = Some(format!(
                    "{}x{} -> {}x{} a {fps} fps · {chunks} segmentos · {} · SR: {} · interpolación: {}",
                    input_size.0,
                    input_size.1,
                    output_size.0,
                    output_size.1,
                    encoder.ffmpeg_name(),
                    sr_model.map_or("lanczos", |model| model.name()),
                    if interpolation { "sí" } else { "no" },
                ));
            }
            Event::Resumed { done, chunks } => {
                let message = resumed_message(done, chunks);
                self.summary = Some(match self.summary.take() {
                    Some(summary) => format!("{summary}\n{message}"),
                    None => message,
                });
            }
            Event::Warning(message) => {
                let name = self
                    .job
                    .as_ref()
                    .and_then(|job| self.queue.iter().find(|item| item.id == job.id))
                    .map(|item| file_name(&item.path))
                    .unwrap_or_default();
                self.warnings.push(format!("{name}: {message}"));
            }
            Event::Progress(progress) => self.progress = Some(progress),
        }
    }

    /// Cancela y espera al hilo, para que borre sus temporales. Al del selector
    /// no se le espera: un diálogo abierto bloquearía el cierre.
    fn shutdown(&mut self) {
        if let Some(job) = self.job.take() {
            job.cancel.store(true, Ordering::Relaxed);
            // Un pánico al salir ya no se puede mostrar.
            let _ = job.handle.join();
        }
    }
}

impl Drop for Model {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Texto de un pánico.
fn panic_message(payload: &(dyn Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|text| (*text).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "error desconocido".to_string())
}

/// Nombre del archivo para mostrar.
fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

fn preset_description(preset: Preset) -> &'static str {
    match preset {
        Preset::Balanced => "Limpieza moderada, para vídeos con defectos leves.",
        Preset::Aggressive => "Limpieza fuerte, para vídeos de mala calidad.",
        Preset::Nuclear => "Limpieza máxima, para material muy degradado.",
    }
}

/// Dibuja un fotograma y aplica lo que pida el usuario.
fn draw(model: &mut Model, ui: &mut egui::Ui) {
    let dropped: Vec<PathBuf> = ui.input(|input| {
        input
            .raw
            .dropped_files
            .iter()
            .map(|file| file.path().to_path_buf())
            .collect()
    });
    for path in dropped {
        model.add(path);
    }

    egui::Panel::bottom("botones").show(ui, |ui| draw_buttons(model, ui));
    egui::CentralPanel::default().show(ui, |ui| {
        egui::ScrollArea::vertical()
            .id_salt("contenido")
            .auto_shrink(false)
            .show(ui, |ui| {
                draw_drop_zone(model, ui);
                ui.add_space(8.0);
                let idle = !model.is_running();
                ui.add_enabled_ui(idle, |ui| draw_settings(&mut model.settings, ui));
                draw_progress(model, ui);
                draw_queue(model, ui);
                draw_warnings(&model.warnings, ui);
            });
    });
}

fn draw_buttons(model: &mut Model, ui: &mut egui::Ui) {
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        let can_start = !model.is_running() && model.has_waiting();
        if ui
            .add_enabled(can_start, egui::Button::new("Iniciar"))
            .clicked()
        {
            model.start();
        }
        let can_cancel = model.is_running() && !model.cancelling;
        if ui
            .add_enabled(can_cancel, egui::Button::new("Cancelar"))
            .clicked()
        {
            model.cancel();
        }
        if ui
            .add_enabled(
                model.has_finished(),
                egui::Button::new("Limpiar terminados"),
            )
            .clicked()
        {
            model.clear_finished();
        }
        if model.cancelling {
            ui.label("Cancelando…");
        }
    });
    ui.add_space(6.0);
}

fn draw_drop_zone(model: &mut Model, ui: &mut egui::Ui) {
    let hovering = ui.input(|input| !input.raw.hovered_files.is_empty());
    let visuals = ui.visuals();
    let (stroke, fill, text) = if hovering {
        (
            egui::Stroke::new(3.0, visuals.selection.stroke.color),
            visuals.selection.bg_fill,
            "Suelta para añadir a la cola",
        )
    } else {
        (
            visuals.widgets.noninteractive.bg_stroke,
            visuals.faint_bg_color,
            "Arrastra aquí tus vídeos",
        )
    };
    egui::Frame::group(ui.style())
        .stroke(stroke)
        .fill(fill)
        // El borde cuenta en el tamaño: con uno más grueso, menos margen.
        .inner_margin(egui::Margin::same(if hovering { 16 } else { 18 }))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.vertical_centered(|ui| {
                ui.heading(text);
                let button = egui::Button::new("Abrir archivo");
                if ui
                    .add_enabled(!model.is_picking(), button)
                    .on_hover_text("Puedes elegir varios vídeos a la vez.")
                    .clicked()
                {
                    model.open_requested = true;
                }
            });
        });
}

fn draw_settings(settings: &mut Settings, ui: &mut egui::Ui) {
    ui.horizontal(|ui| {
        ui.label("Preset:");
        egui::ComboBox::from_id_salt("preset")
            .selected_text(settings.preset.name())
            .show_ui(ui, |ui| {
                for preset in Preset::ALL {
                    ui.selectable_value(&mut settings.preset, preset, preset.name());
                }
            });
    });
    ui.label(preset_description(settings.preset));
    if settings.preset != Preset::Balanced && settings.use_ai {
        ui.colored_label(
            ui.visuals().warn_fg_color,
            "Con IA puede tardar muchas horas por película.",
        );
    }
    ui.horizontal(|ui| {
        ui.label("Escala:");
        ui.radio_value(&mut settings.upscale, Upscale::X2, "2x");
        ui.radio_value(&mut settings.upscale, Upscale::X4, "4x");
        ui.separator();
        ui.label("Códec:");
        ui.radio_value(&mut settings.codec, Codec::H264, "H.264");
        ui.radio_value(&mut settings.codec, Codec::Hevc, "HEVC");
    });
    ui.horizontal(|ui| {
        ui.label("Formato:");
        ui.radio_value(&mut settings.container, Container::Mp4, "MP4")
            .on_hover_text("El más compatible.");
        ui.radio_value(&mut settings.container, Container::Mkv, "MKV")
            .on_hover_text("Conserva todos los subtítulos y sus estilos.");
    });
    ui.horizontal(|ui| {
        ui.checkbox(&mut settings.use_ai, "Usar IA");
        ui.add_enabled_ui(settings.use_ai, |ui| {
            ui.checkbox(&mut settings.double_fps, "Duplicar FPS (RIFE)");
        });
    });
}

fn draw_progress(model: &Model, ui: &mut egui::Ui) {
    if model.summary.is_none() && !model.is_running() {
        return;
    }
    ui.separator();
    if let Some(summary) = &model.summary {
        ui.label(summary);
    }
    let Some(job) = &model.job else {
        return;
    };
    let progress = model.progress.as_ref();
    let fraction = progress.map_or(0.0, |progress| progress.total_fraction);
    ui.add(egui::ProgressBar::new(fraction as f32).show_percentage());
    let segment = match progress {
        Some(progress) if progress.chunk > 0 => {
            format!("segmento {}/{} · ", progress.chunk, progress.chunks)
        }
        _ => String::new(),
    };
    ui.label(format!(
        "{segment}fase: {}",
        progress.map_or("preparación", |progress| progress.phase.name())
    ));
    ui.label(format!(
        "Transcurrido {} · ETA {}",
        format_eta(Some(job.started.elapsed())),
        format_eta(progress.and_then(|progress| progress.eta))
    ));
}

fn draw_queue(model: &mut Model, ui: &mut egui::Ui) {
    if model.queue.is_empty() {
        return;
    }
    ui.separator();
    ui.strong("Cola");
    let mut action = None;
    for item in &model.queue {
        ui.push_id(item.id, |ui| {
            ui.horizontal(|ui| {
                if item.status == Status::Waiting && ui.small_button("Quitar").clicked() {
                    action = Some(Action::Remove(item.id));
                }
                ui.add(egui::Label::new(file_name(&item.path)).truncate())
                    .on_hover_text(item.path.display().to_string());
            });
            match &item.status {
                Status::Waiting => ui.weak("En espera"),
                Status::Processing => ui.label("Procesando…"),
                Status::Done(output) => ui.label(format!("Terminado: {}", output.display())),
                Status::Failed(message) => {
                    ui.colored_label(ui.visuals().error_fg_color, format!("Error: {message}"))
                }
                Status::Cancelled => ui.weak("Cancelado"),
            };
            if matches!(item.status, Status::Failed(_) | Status::Cancelled) {
                let free = !model.is_queued(&item.path);
                ui.horizontal(|ui| {
                    let retry = if let Some(saved) = item.saved {
                        ui.label(format!(
                            "Guardado: {} de {} segmentos",
                            saved.done, saved.chunks
                        ));
                        "Reanudar"
                    } else {
                        "Reintentar"
                    };
                    if ui.add_enabled(free, egui::Button::new(retry)).clicked() {
                        action = Some(Action::Requeue(item.id));
                    }
                    if item.saved.is_some() && ui.button("Descartar").clicked() {
                        action = Some(Action::Discard(item.id));
                    }
                });
            }
        });
    }
    match action {
        Some(Action::Remove(id)) => model.remove(id),
        Some(Action::Requeue(id)) => model.requeue(id),
        Some(Action::Discard(id)) => model.discard(id),
        None => {}
    }
}

/// Lo que se pide sobre un vídeo de la cola.
enum Action {
    Remove(u64),
    Requeue(u64),
    Discard(u64),
}

fn draw_warnings(warnings: &[String], ui: &mut egui::Ui) {
    if warnings.is_empty() {
        return;
    }
    ui.separator();
    ui.strong("Avisos");
    egui::ScrollArea::vertical()
        .id_salt("avisos")
        .max_height(110.0)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            for warning in warnings {
                ui.colored_label(ui.visuals().warn_fg_color, warning);
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoder::Encoder;
    use crate::filters::FrameRate;
    use crate::pipeline::Phase;
    use crate::tools::Cancelled;

    fn model(
        restore: impl Fn(&Options, &AtomicBool, &mut dyn FnMut(Event)) -> anyhow::Result<PathBuf>
        + Send
        + Sync
        + 'static,
    ) -> Model {
        Model::new(Arc::new(restore), Arc::new(|| {}))
    }

    /// Atiende mensajes hasta que se cumpla `done`.
    fn poll_until(model: &mut Model, done: impl Fn(&Model) -> bool) {
        let start = Instant::now();
        loop {
            model.poll();
            if done(model) {
                return;
            }
            assert!(start.elapsed() < Duration::from_secs(10), "sin respuesta");
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn settle(model: &mut Model) {
        poll_until(model, |model| !model.is_running());
    }

    fn statuses(model: &Model) -> Vec<Status> {
        model.queue.iter().map(|item| item.status.clone()).collect()
    }

    /// Informa de todo tipo de eventos y espera a que se cancele.
    fn until_cancelled(
        _: &Options,
        cancel: &AtomicBool,
        on_event: &mut dyn FnMut(Event),
    ) -> anyhow::Result<PathBuf> {
        on_event(Event::Started {
            input_size: (640, 480),
            output_size: (1280, 960),
            fps: FrameRate::new(25, 1)?,
            chunks: 4,
            encoder: Encoder::Libx264,
            sr_model: None,
            interpolation: false,
        });
        on_event(Event::Warning("sin audio".to_string()));
        on_event(Event::Progress(Progress {
            phase: Phase::Encode,
            chunk: 2,
            chunks: 4,
            chunk_fraction: 0.5,
            total_fraction: 0.375,
            elapsed: Duration::from_secs(9),
            eta: Some(Duration::from_secs(15)),
        }));
        while !cancel.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(1));
        }
        Err(Cancelled.into())
    }

    #[test]
    fn las_opciones_llevan_el_formato() {
        let mut settings = Settings::default();
        let input = Path::new("a.avi");
        assert_eq!(settings.options(input).container, Container::Mp4);

        settings.container = Container::Mkv;

        assert_eq!(settings.options(input).container, Container::Mkv);
        assert_eq!(settings.options(input).output, None);
    }

    #[test]
    fn procesa_la_cola_y_sigue_tras_un_error() {
        let mut model = model(|options, _, _| {
            if options.input == Path::new("mala.avi") {
                anyhow::bail!("archivo dañado");
            }
            Ok(options.input.with_extension("mp4"))
        });
        model.add("mala.avi".into());
        model.add("buena.avi".into());

        model.start();
        settle(&mut model);

        assert_eq!(
            statuses(&model),
            [
                Status::Failed("archivo dañado".to_string()),
                Status::Done("buena.mp4".into()),
            ]
        );
        model.clear_finished();
        assert!(model.queue.is_empty());
    }

    #[test]
    fn cancelar_detiene_la_cola() {
        let mut model = model(until_cancelled);
        model.add("a.avi".into());
        model.add("b.avi".into());

        model.start();
        model.cancel();
        assert!(model.cancelling);
        settle(&mut model);

        assert_eq!(statuses(&model), [Status::Cancelled, Status::Waiting]);
        assert!(!model.cancelling);
    }

    #[test]
    fn un_panico_se_muestra_como_error() {
        let mut model = model(|options, _, _| {
            assert!(options.input != Path::new("a.avi"), "explosión");
            Ok("b.mp4".into())
        });
        model.add("a.avi".into());
        model.add("b.avi".into());

        model.start();
        settle(&mut model);

        let statuses = statuses(&model);
        assert!(
            matches!(&statuses[0], Status::Failed(message) if message.contains("explosión")),
            "{statuses:?}"
        );
        assert_eq!(statuses[1], Status::Done("b.mp4".into()));
    }

    #[test]
    fn ignora_carpetas_y_duplicados_pendientes() {
        let tmp = tempfile::tempdir().expect("directorio temporal");
        let mut model = model(|_, _, _| Ok("salida.mp4".into()));

        model.add(tmp.path().to_path_buf());
        model.add("a.avi".into());
        model.add("a.avi".into());
        assert_eq!(model.queue.len(), 1);

        model.start();
        settle(&mut model);
        // Ya terminado, se puede volver a añadir.
        model.add("a.avi".into());
        assert_eq!(model.queue.len(), 2);

        let id = model.queue[1].id;
        model.remove(model.queue[0].id);
        assert_eq!(model.queue.len(), 2);
        model.remove(id);
        assert_eq!(model.queue.len(), 1);
    }

    #[test]
    fn reanuda_con_sus_opciones_y_descarta() {
        let tmp = tempfile::tempdir().expect("directorio temporal");
        let input = tmp.path().join("peli.avi");
        std::fs::write(&input, b"x").expect("crear archivo");
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let record = Arc::clone(&seen);
        let mut model = model(move |options, _, on_event| {
            record.lock().expect("registro").push(options.clone());
            on_event(Event::Resumed { done: 2, chunks: 4 });
            crate::resume::tests::save_job(options, 2);
            anyhow::bail!("fallo de la GPU")
        });
        let ctx = egui::Context::default();
        let shows = |found: &[String], text: &str| found.iter().any(|t| t.contains(text));
        model.add(input);
        model.start();
        settle(&mut model);

        let id = model.queue[0].id;
        assert_eq!(model.queue[0].saved, Some(SavedJob { done: 2, chunks: 4 }));
        let found = frame(&ctx, &mut model);
        for text in [
            "Guardado: 2 de 4",
            "Reanudar",
            "Descartar",
            "reanudando: 2 de 4",
        ] {
            assert!(shows(&found, text), "{text}: {found:?}");
        }

        model.settings.preset = Preset::Nuclear;
        model.requeue(id);
        assert_eq!(statuses(&model), [Status::Waiting]);
        model.start();
        settle(&mut model);
        {
            let seen = seen.lock().expect("registro");
            assert_eq!(seen.len(), 2);
            assert_eq!(seen[0], seen[1]);
        }

        model.discard(id);
        assert_eq!(model.queue[0].saved, None);
        let options = model.queue[0].options.clone().expect("opciones");
        assert_eq!(pipeline::saved_job(&options), None);
        assert!(shows(&frame(&ctx, &mut model), "Reintentar"));

        // Sin nada guardado, se usan las opciones actuales.
        model.requeue(id);
        assert_eq!(model.queue[0].options, None);
    }

    #[test]
    fn recoge_el_avance_y_los_avisos() {
        let mut model = model(until_cancelled);
        model.add("peli.avi".into());

        model.start();
        poll_until(&mut model, |model| model.progress.is_some());

        let summary = model.summary.as_deref().expect("resumen");
        assert!(summary.contains("640x480 -> 1280x960"), "{summary}");
        assert!(summary.contains("lanczos"), "{summary}");
        assert_eq!(model.warnings, ["peli.avi: sin audio"]);
        assert_eq!(model.progress.map(|progress| progress.chunk), Some(2));
        model.shutdown();
        assert!(!model.is_running());
    }

    /// Textos pintados en `shape`, con el centro de cada uno.
    fn texts(shape: &egui::Shape, found: &mut Vec<(String, egui::Pos2)>) {
        match shape {
            egui::Shape::Text(text) => found.push((
                text.galley.text().to_string(),
                text.visual_bounding_rect().center(),
            )),
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| texts(shape, found)),
            _ => {}
        }
    }

    /// Dibuja un fotograma sin ventana, con `events` como entrada.
    fn draw_frame(
        ctx: &egui::Context,
        model: &mut Model,
        events: Vec<egui::Event>,
    ) -> Vec<(String, egui::Pos2)> {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(560.0, 900.0),
            )),
            events,
            ..Default::default()
        };
        let output = ctx.run_ui(input, |ui| draw(model, ui));
        let mut found = Vec::new();
        for clipped in &output.shapes {
            texts(&clipped.shape, &mut found);
        }
        output.drop_without_applying_deltas();
        found
    }

    /// Dibuja dos fotogramas sin ventana y devuelve sus textos.
    fn frame(ctx: &egui::Context, model: &mut Model) -> Vec<String> {
        draw_frame(ctx, model, Vec::new());
        let found: Vec<String> = draw_frame(ctx, model, Vec::new())
            .into_iter()
            .map(|(text, _)| text)
            .collect();
        assert!(
            !found.iter().any(|text| text.contains("use of")),
            "ids duplicados: {found:?}"
        );
        found
    }

    #[test]
    fn elegir_anade_a_la_cola_con_un_solo_selector() {
        let mut model = model(|_, _, _| Ok("salida.mp4".into()));
        model.add("a.avi".into());
        let (release, gate) = mpsc::channel::<()>();

        model.pick(move || {
            gate.recv_timeout(Duration::from_secs(10)).ok()?;
            Some(vec!["a.avi".into(), "b.avi".into(), "c.avi".into()])
        });
        assert!(model.is_picking());
        let ran = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&ran);
        model.pick(move || {
            flag.store(true, Ordering::Relaxed);
            None
        });
        release.send(()).expect("selector abierto");
        poll_until(&mut model, |model| !model.is_picking());

        assert!(!ran.load(Ordering::Relaxed));
        let paths: Vec<PathBuf> = model.queue.iter().map(|item| item.path.clone()).collect();
        assert_eq!(paths, ["a.avi", "b.avi", "c.avi"].map(PathBuf::from));
    }

    #[test]
    fn cancelar_o_fallar_el_selector_lo_libera() {
        let mut model = model(|_, _, _| Ok("salida.mp4".into()));

        model.pick(|| None);
        poll_until(&mut model, |model| !model.is_picking());
        assert!(model.queue.is_empty());
        assert!(model.warnings.is_empty());

        model.pick(|| panic!("sin diálogo"));
        poll_until(&mut model, |model| !model.is_picking());
        assert!(model.queue.is_empty());
        assert_eq!(model.warnings, ["no se pudo abrir el selector de archivos"]);
    }

    #[test]
    fn el_boton_pide_abrir_archivos() {
        let ctx = egui::Context::default();
        let mut model = model(|_, _, _| Ok("salida.mp4".into()));
        frame(&ctx, &mut model);
        let (_, pos) = draw_frame(&ctx, &mut model, Vec::new())
            .into_iter()
            .find(|(text, _)| text == "Abrir archivo")
            .expect("botón");
        assert!(!model.open_requested);

        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let press = vec![egui::Event::PointerMoved(pos), button(true)];
        draw_frame(&ctx, &mut model, press);
        draw_frame(&ctx, &mut model, vec![button(false)]);

        assert!(model.open_requested);
    }

    #[test]
    fn dibuja_los_estados_sin_ventana() {
        let ctx = egui::Context::default();
        let mut model = model(|options, cancel, on_event| {
            until_cancelled(options, cancel, on_event)?;
            Ok("salida.mp4".into())
        });
        let shows = |found: &[String], text: &str| found.iter().any(|t| t.contains(text));

        let found = frame(&ctx, &mut model);
        for text in ["Arrastra", "Abrir archivo", "Formato", "MP4", "MKV"] {
            assert!(shows(&found, text), "{text}: {found:?}");
        }
        model.add("uno/a.avi".into());
        model.add("dos/a.avi".into());
        assert!(shows(&frame(&ctx, &mut model), "En espera"));

        model.start();
        poll_until(&mut model, |model| model.progress.is_some());
        assert!(shows(&frame(&ctx, &mut model), "segmento 2/4"));
        model.cancel();
        assert!(shows(&frame(&ctx, &mut model), "Cancelando"));
        settle(&mut model);

        model.queue[0].status = Status::Failed("fallo de prueba".to_string());
        assert!(shows(&frame(&ctx, &mut model), "fallo de prueba"));
    }
}
