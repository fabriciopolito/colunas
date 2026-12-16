//! Fila de operações de arquivo.
//!
//! Todas as operações demoradas (copiar, mover, comprimir, extrair...)
//! passam por aqui. Elas aparecem juntas numa janela só, "Operações de
//! arquivo", onde cada uma pode ser pausada, continuada ou cancelada.
//!
//! - **Fila:** as operações pesadas (copiar, mover para outro disco,
//!   comprimir, extrair) rodam uma de cada vez, na ordem em que foram
//!   pedidas, para não disputarem o disco. As que esperam podem subir ou
//!   descer na fila. As rápidas (Lixeira, renomear, mover no mesmo disco)
//!   não esperam: começam na hora.
//! - **Pausar:** a operação para no meio do arquivo e continua do mesmo
//!   ponto.
//! - **Limite de velocidade:** vale para todas as operações e fica
//!   guardado nas preferências.
//!
//! A janela só aparece se alguma operação demorar mais de 0,6 s (ou se
//! houver algo esperando na fila) e some sozinha quando tudo termina.
//! Fechá-la não cancela nada: as operações continuam, e um círculo de
//! andamento na barra de ferramentas (visível só enquanto há operações) a
//! reabre com um clique. Ela também volta pelo menu ≡, pela paleta de
//! comandos (“Operações de arquivo”) ou na próxima operação.
//!
//! - **Fechar o Colunas com operações em andamento:** fechar a última
//!   janela pergunta antes (`confirm_close`): não fechar, continuar em
//!   segundo plano (a janela some, as operações terminam e o Colunas sai
//!   sozinho) ou cancelar as operações e fechar (depois de elas limparem
//!   os arquivos provisórios). Sem isso, o app fecharia e as operações
//!   seriam interrompidas no meio.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gtk::prelude::*;
use gtk::{gdk, gio, glib};

use crate::{oplog, util};

/// Limite de velocidade em bytes por segundo (0 = sem limite).
static SPEED_LIMIT: AtomicU64 = AtomicU64::new(0);

/// Opções do limite de velocidade (bytes por segundo; 0 = sem limite).
const LIMITS: [u64; 7] = [0, 1_000_000, 5_000_000, 10_000_000, 25_000_000, 50_000_000, 100_000_000];

/// A janela só aparece se a operação passar deste tempo (microssegundos).
const SHOW_AFTER: i64 = 600_000;

// ----------------------------------------------------------------------
// Andamento (compartilhado entre a thread de trabalho e a interface)
// ----------------------------------------------------------------------

#[derive(Default)]
pub struct Progress {
    pub total: AtomicU64,
    pub done: AtomicU64,
    pub finished: AtomicBool,
    pub paused: AtomicBool,
    pub current: Mutex<String>,
    pub errors: Mutex<Vec<String>>,
    /// (origem, destino) de cada item que deu certo.
    pub results: Mutex<Vec<(gio::File, gio::File)>>,
    /// Destinos onde uma pasta foi mesclada com outra que já existia.
    pub merged: Mutex<Vec<gio::File>>,
    /// Itens que falharam por falta de permissão: no fim, o Colunas
    /// oferece fazê-los como administrador (`admin.rs`).
    pub denied: Mutex<Vec<crate::admin::AdminOp>>,
    /// Controle do limite de velocidade: (início, bytes feitos no início,
    /// limite em vigor).
    pace: Mutex<Option<(Instant, u64, u64)>>,
}

impl Progress {
    /// Depois de um panic na thread da operação: as travas que ela segurava
    /// naquele instante ficam "envenenadas", e a interface cairia ao ler o
    /// andamento (`lock().unwrap()`). O conteúdo delas continua válido (só
    /// listas e textos), então basta limpar o aviso.
    fn recover_after_panic(&self) {
        self.current.clear_poison();
        self.errors.clear_poison();
        self.results.clear_poison();
        self.merged.clear_poison();
        self.denied.clear_poison();
        self.pace.clear_poison();
        self.paused.store(false, Ordering::Relaxed);
    }

    /// Chamado pela thread de trabalho entre um pedaço e outro: espera
    /// enquanto a operação estiver pausada e segura a velocidade dentro
    /// do limite. Volta na hora se a operação for cancelada.
    pub fn checkpoint(&self, c: &gio::Cancellable) {
        loop {
            if c.is_cancelled() {
                return;
            }
            if self.paused.load(Ordering::Relaxed) {
                *self.pace.lock().unwrap() = None;
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            let limit = SPEED_LIMIT.load(Ordering::Relaxed);
            let done = self.done.load(Ordering::Relaxed);
            let mut pace = self.pace.lock().unwrap();
            if limit == 0 {
                *pace = None;
                return;
            }
            let Some((start, base, l)) = *pace else {
                *pace = Some((Instant::now(), done, limit));
                return;
            };
            if l != limit || done < base {
                *pace = Some((Instant::now(), done, limit));
                return;
            }
            let target = Duration::from_secs_f64((done - base) as f64 / limit as f64);
            let elapsed = start.elapsed();
            if elapsed >= target {
                // Ficou para trás (disco lento): não acumula "crédito" para
                // depois passar do limite.
                if elapsed > target + Duration::from_secs(1) {
                    *pace = Some((Instant::now(), done, limit));
                }
                return;
            }
            drop(pace);
            std::thread::sleep((target - elapsed).min(Duration::from_millis(100)));
        }
    }
}

// ----------------------------------------------------------------------
// A fila
// ----------------------------------------------------------------------

type Work = Box<dyn FnOnce(&Progress, &gio::Cancellable) + Send>;
type Finish = Box<dyn FnOnce(&Progress)>;

struct Job {
    id: u64,
    title: String,
    /// Como entra no histórico.
    kind: oplog::Kind,
    /// Feita como administrador (anotado no histórico).
    admin: bool,
    /// Operação pesada: espera a vez na fila.
    queued: bool,
    parent: Option<gtk::Window>,
    created: i64,
    /// Quando a thread começou (para a duração no histórico).
    started_at: Cell<Option<i64>>,
    progress: Arc<Progress>,
    cancellable: gio::Cancellable,
    /// O trabalho ainda não começado (`None` depois de começar).
    work: RefCell<Option<Work>>,
    on_finish: RefCell<Option<Finish>>,
    /// Amostras (tempo, bytes feitos) dos últimos segundos, para a velocidade.
    samples: RefCell<VecDeque<(i64, u64)>>,
}

impl Job {
    fn started(&self) -> bool {
        self.work.borrow().is_none()
    }
    fn waiting(&self) -> bool {
        !self.started() && !self.progress.finished.load(Ordering::SeqCst)
    }
    fn running(&self) -> bool {
        self.started() && !self.progress.finished.load(Ordering::SeqCst)
    }
}

#[derive(Default)]
struct Manager {
    jobs: Vec<Rc<Job>>,
    window: Option<OpsWindow>,
    ticking: bool,
    /// O usuário fechou a janela: ela só volta quando pedida ou numa
    /// operação nova.
    hidden: bool,
    next_id: u64,
    limit_loaded: bool,
    /// Indicadores na barra de ferramentas de cada janela.
    indicators: Vec<(glib::WeakRef<gtk::ToolItem>, glib::WeakRef<gtk::DrawingArea>)>,
    /// Andamento geral (0 a 1) mostrado no indicador; `None` quando ainda
    /// não se sabe o tamanho total.
    overall: Option<f64>,
    /// Perguntas abertas durante uma operação ("Item já existe") e a
    /// janela que as pediu. Ficam sempre na frente da janela de operações.
    questions: Vec<(glib::WeakRef<gtk::Window>, Option<glib::WeakRef<gtk::Window>>)>,
    /// A última janela foi fechada com operações em andamento: o app fica
    /// vivo até elas terminarem.
    exit_hold: Option<(gio::ApplicationHoldGuard, Exit)>,
}

/// Como sair do Colunas quando ainda há operações.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Exit {
    /// Deixa as operações terminarem (e as mensagens do fim serem lidas).
    Background,
    /// Cancela as operações e sai assim que elas pararem.
    Cancel,
}

thread_local! {
    static MANAGER: RefCell<Manager> = RefCell::new(Manager::default());
}

/// Põe uma operação na fila. `work` roda numa thread (informando o
/// andamento em `Progress`); `on_finish` roda na interface quando ela
/// terminar, foi cancelada ou nem chegou a começar. `kind` diz como ela
/// entra no histórico de operações.
pub fn submit(
    parent: Option<gtk::Window>,
    title: String,
    queued: bool,
    kind: oplog::Kind,
    work: impl FnOnce(&Progress, &gio::Cancellable) + Send + 'static,
    on_finish: impl FnOnce(&Progress) + 'static,
) {
    submit_inner(parent, title, queued, kind, false, Box::new(work), Box::new(on_finish));
}

/// Como `submit`, para uma operação feita como administrador.
pub fn submit_admin(
    parent: Option<gtk::Window>,
    title: String,
    queued: bool,
    kind: oplog::Kind,
    work: impl FnOnce(&Progress, &gio::Cancellable) + Send + 'static,
    on_finish: impl FnOnce(&Progress) + 'static,
) {
    submit_inner(parent, title, queued, kind, true, Box::new(work), Box::new(on_finish));
}

fn submit_inner(
    parent: Option<gtk::Window>,
    title: String,
    queued: bool,
    kind: oplog::Kind,
    admin: bool,
    work: Work,
    on_finish: Finish,
) {
    MANAGER.with(|m| {
        let mut m = m.borrow_mut();
        if !m.limit_loaded {
            m.limit_loaded = true;
            SPEED_LIMIT.store(crate::settings::load_speed_limit(), Ordering::Relaxed);
        }
        m.next_id += 1;
        let job = Job {
            id: m.next_id,
            title,
            kind,
            admin,
            queued,
            parent,
            created: glib::monotonic_time(),
            started_at: Cell::new(None),
            progress: Arc::new(Progress::default()),
            cancellable: gio::Cancellable::new(),
            work: RefCell::new(Some(work)),
            on_finish: RefCell::new(Some(on_finish)),
            samples: RefCell::new(VecDeque::new()),
        };
        m.jobs.push(Rc::new(job));
        m.hidden = false;
    });
    pump();
    ensure_ticking();
}

/// Mostra a janela de operações (paleta de comandos). Sem nada em
/// andamento, avisa que não há operações.
pub fn show_window(parent: Option<gtk::Window>) {
    let empty = MANAGER.with(|m| {
        let mut m = m.borrow_mut();
        m.hidden = false;
        m.jobs.is_empty()
    });
    if empty {
        util::show_info(parent.as_ref(), tr!("Nenhuma operação em andamento"), tr!("Cópias, movimentos, compressões e extrações aparecem aqui enquanto acontecem."));
        return;
    }
    refresh_window(true);
}

fn start(job: &Rc<Job>) {
    let Some(work) = job.work.borrow_mut().take() else { return };
    job.started_at.set(Some(glib::monotonic_time()));
    let progress = job.progress.clone();
    let cancellable = job.cancellable.clone();
    std::thread::spawn(move || run_work(work, &progress, &cancellable));
}

/// Roda o trabalho de uma operação (na thread dela) e sempre a marca como
/// terminada, mesmo que o trabalho pare no meio por um erro interno (um
/// "panic": por exemplo, uma biblioteca de descompactação diante de um
/// arquivo malformado). Sem isso, a operação ficaria para sempre na janela,
/// a fila não andaria mais e fechar o Colunas esperaria por ela sem fim.
/// O que já foi feito antes do erro continua registrado.
fn run_work(work: Work, progress: &Progress, cancellable: &gio::Cancellable) {
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(progress, cancellable)));
    if outcome.is_err() {
        progress.recover_after_panic();
        progress
            .errors
            .lock()
            .unwrap()
            .push(tr!("A operação parou por um erro interno inesperado.").to_string());
    }
    progress.finished.store(true, Ordering::SeqCst);
}

/// Começa o que pode começar: as operações rápidas na hora e, se nenhuma
/// pesada estiver rodando, a primeira da fila.
fn pump() {
    let to_start: Vec<Rc<Job>> = MANAGER.with(|m| {
        let m = m.borrow();
        let mut out: Vec<Rc<Job>> = m.jobs.iter().filter(|j| !j.queued && j.waiting()).cloned().collect();
        let busy = m.jobs.iter().any(|j| j.queued && j.running());
        if !busy {
            if let Some(next) = m.jobs.iter().find(|j| j.queued && j.waiting()) {
                out.push(next.clone());
            }
        }
        out
    });
    for job in &to_start {
        start(job);
    }
}

fn ensure_ticking() {
    let already = MANAGER.with(|m| std::mem::replace(&mut m.borrow_mut().ticking, true));
    if already {
        return;
    }
    glib::timeout_add_local(Duration::from_millis(100), || {
        if tick() {
            glib::ControlFlow::Continue
        } else {
            MANAGER.with(|m| m.borrow_mut().ticking = false);
            glib::ControlFlow::Break
        }
    });
}

/// Uma volta do relógio: conclui o que terminou, começa o próximo da fila
/// e atualiza a janela. Devolve `false` quando não sobra nada.
fn tick() -> bool {
    let finished: Vec<Rc<Job>> = MANAGER.with(|m| {
        let mut m = m.borrow_mut();
        let (done, alive): (Vec<_>, Vec<_>) =
            m.jobs.drain(..).partition(|j| j.progress.finished.load(Ordering::SeqCst));
        m.jobs = alive;
        done
    });
    // Fora do empréstimo: o `on_finish` pode pôr outra operação na fila.
    for job in finished {
        log_finished(&job);
        if let Some(f) = job.on_finish.borrow_mut().take() {
            f(&job.progress);
        }
    }
    pump();
    let any = MANAGER.with(|m| !m.borrow().jobs.is_empty());
    refresh_window(false);
    if !any {
        release_exit_hold();
    }
    any
}

// ----------------------------------------------------------------------
// Fechar o Colunas com operações em andamento
// ----------------------------------------------------------------------

/// O app já está esperando as operações para sair (a pergunta foi feita).
pub fn closing_in_background() -> bool {
    MANAGER.with(|m| m.borrow().exit_hold.is_some())
}

/// Títulos das operações que ainda não terminaram.
pub fn pending_titles() -> Vec<String> {
    MANAGER.with(|m| {
        m.borrow()
            .jobs
            .iter()
            .filter(|j| !j.progress.finished.load(Ordering::SeqCst))
            .map(|j| j.title.clone())
            .collect()
    })
}

const R_BACKGROUND: u16 = 1;
const R_CANCEL_ALL: u16 = 2;

/// Pergunta o que fazer ao fechar a última janela com operações em
/// andamento. Se a resposta for fechar, fecha `window` de novo (a segunda
/// vez passa direto, porque o app já está esperando as operações).
pub fn confirm_close(window: &gtk::ApplicationWindow, titles: Vec<String>) {
    let n = titles.len();
    let mut list: Vec<String> = titles.iter().take(3).map(|t| format!("• {t}")).collect();
    if n > 3 {
        list.push(tr!("… e mais {}", n - 3));
    }
    let secondary = format!(
        "{}\n\n{}",
        list.join("\n"),
        tr!("Se o Colunas fechar agora, o que ainda não terminou seria interrompido. \
         “Continuar em segundo plano” fecha a janela e deixa a janela “Operações de \
         arquivo” aberta; o Colunas sai sozinho quando tudo terminar.")
    );
    let dialog = gtk::MessageDialog::new(
        Some(window),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        gtk::MessageType::Warning,
        gtk::ButtonsType::None,
        &trn!("Há {} operação em andamento", "Há {} operações em andamento", n),
    );
    dialog.set_secondary_text(Some(&secondary));
    let cancel_all = dialog.add_button(tr!("Cancelar operações e fechar"), gtk::ResponseType::Other(R_CANCEL_ALL));
    cancel_all.style_context().add_class("destructive-action");
    dialog.add_button(tr!("Continuar em segundo plano"), gtk::ResponseType::Other(R_BACKGROUND));
    dialog.add_button(tr!("Não fechar"), gtk::ResponseType::Cancel);
    dialog.set_default_response(gtk::ResponseType::Cancel);
    let window = window.clone();
    dialog.connect_response(move |d, response| {
        // destroy (e não close): fechar pelo X também chega aqui.
        unsafe { d.destroy() };
        let how = match response {
            gtk::ResponseType::Other(R_BACKGROUND) => Exit::Background,
            gtk::ResponseType::Other(R_CANCEL_ALL) => Exit::Cancel,
            _ => return, // Não fechar
        };
        let Some(app) = window.application() else { return };
        finish_before_exit(&app, how);
        window.close();
    });
    dialog.show();
}

/// Segura o app vivo até as operações terminarem (canceladas ou não).
fn finish_before_exit(app: &gtk::Application, how: Exit) {
    MANAGER.with(|m| {
        let mut m = m.borrow_mut();
        if m.exit_hold.is_none() {
            m.exit_hold = Some((app.hold(), how));
        }
    });
    match how {
        Exit::Cancel => {
            let ids: Vec<u64> = MANAGER.with(|m| m.borrow().jobs.iter().map(|j| j.id).collect());
            for id in ids {
                cancel(id);
            }
        }
        // A janela de operações fica à vista: é o que sobra do Colunas.
        Exit::Background => refresh_window(true),
    }
    if MANAGER.with(|m| m.borrow().jobs.is_empty()) {
        // Terminaram enquanto a pergunta estava aberta.
        release_exit_hold();
    } else {
        ensure_ticking();
    }
}

/// Acabaram as operações: solta o app. Em segundo plano, espera antes as
/// mensagens do fim (erros, pedido de administrador) serem fechadas, e
/// também as operações novas que elas começarem.
fn release_exit_hold() {
    let Some((guard, how)) = MANAGER.with(|m| m.borrow_mut().exit_hold.take()) else { return };
    if how == Exit::Cancel {
        drop(guard);
        return;
    }
    let mut guard = Some(guard);
    glib::timeout_add_local(Duration::from_millis(300), move || {
        let busy = MANAGER.with(|m| !m.borrow().jobs.is_empty())
            || gtk::Window::list_toplevels().iter().any(|w| w.is_visible());
        if busy {
            glib::ControlFlow::Continue
        } else {
            guard.take();
            glib::ControlFlow::Break
        }
    });
}

/// Registra a operação no histórico (antes do `on_finish`, que consome os
/// erros e os resultados).
fn log_finished(job: &Job) {
    let p = &job.progress;
    let items: Vec<gio::File> = p.results.lock().unwrap().iter().map(|(_, d)| d.clone()).collect();
    let mut errors = p.errors.lock().unwrap().clone();
    for op in p.denied.lock().unwrap().iter() {
        let name = op.a.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        errors.push(tr!("“{}”: sem permissão", name));
    }
    let duration_ms = job
        .started_at
        .get()
        .map(|t| ((glib::monotonic_time() - t).max(0) / 1000) as u64)
        .unwrap_or(0);
    let mut entry = oplog::Entry::new(
        job.kind,
        &items,
        &job.title,
        job.cancellable.is_cancelled(),
        errors,
        p.done.load(Ordering::Relaxed),
        duration_ms,
    );
    if job.admin && !entry.title.contains(tr!("administrador")) {
        entry.title.push_str(tr!(" (como administrador)"));
    }
    oplog::record(entry);
}

fn job_by_id(id: u64) -> Option<Rc<Job>> {
    MANAGER.with(|m| m.borrow().jobs.iter().find(|j| j.id == id).cloned())
}

fn toggle_pause(id: u64) {
    if let Some(job) = job_by_id(id) {
        let p = &job.progress.paused;
        p.store(!p.load(Ordering::Relaxed), Ordering::Relaxed);
        job.samples.borrow_mut().clear();
    }
    refresh_window(false);
}

fn cancel(id: u64) {
    let Some(job) = job_by_id(id) else { return };
    job.cancellable.cancel();
    job.progress.paused.store(false, Ordering::Relaxed);
    if job.work.borrow_mut().take().is_some() {
        // Ainda esperava na fila: sai sem ter feito nada.
        job.progress.finished.store(true, Ordering::SeqCst);
    }
    refresh_window(false);
}

/// Troca a operação de lugar com a vizinha que também espera na fila.
fn move_in_queue(id: u64, up: bool) {
    MANAGER.with(|m| {
        let mut m = m.borrow_mut();
        let waiting: Vec<usize> = (0..m.jobs.len()).filter(|&i| m.jobs[i].queued && m.jobs[i].waiting()).collect();
        let Some(pos) = waiting.iter().position(|&i| m.jobs[i].id == id) else { return };
        let other = if up { pos.checked_sub(1) } else { Some(pos + 1).filter(|&p| p < waiting.len()) };
        if let Some(other) = other {
            m.jobs.swap(waiting[pos], waiting[other]);
        }
    });
    refresh_window(false);
}

fn set_limit(limit: u64) {
    SPEED_LIMIT.store(limit, Ordering::Relaxed);
    crate::settings::save_speed_limit(limit);
}

// ----------------------------------------------------------------------
// Indicador na barra de ferramentas
// ----------------------------------------------------------------------

/// Botão para a barra de ferramentas que só aparece enquanto há operações
/// em andamento: um círculo que se enche conforme o andamento geral. Um
/// clique abre a janela "Operações de arquivo".
pub fn indicator() -> gtk::ToolItem {
    let area = gtk::DrawingArea::new();
    area.set_size_request(16, 16);
    area.set_valign(gtk::Align::Center);
    area.connect_draw(|area, cr| {
        draw_pie(area, cr);
        glib::Propagation::Proceed
    });

    let button = gtk::Button::new();
    button.add(&area);
    button.set_margin_end(6);
    button.connect_clicked(|b| show_window(util::parent_window(b)));

    let item = gtk::ToolItem::new();
    item.add(&button);
    item.set_no_show_all(true);
    button.show_all();

    MANAGER.with(|m| {
        let mut m = m.borrow_mut();
        m.indicators.retain(|(i, _)| i.upgrade().is_some());
        m.indicators.push((item.downgrade(), area.downgrade()));
    });
    let jobs = MANAGER.with(|m| m.borrow().jobs.clone());
    update_indicators(&jobs);
    item
}

/// Desenha o círculo: o fundo apagado e a parte feita na cor do texto.
/// Sem tamanho total conhecido, um arco gira.
fn draw_pie(area: &gtk::DrawingArea, cr: &gtk::cairo::Context) {
    let w = area.allocated_width() as f64;
    let h = area.allocated_height() as f64;
    let (cx, cy, r) = (w / 2.0, h / 2.0, w.min(h) / 2.0 - 1.0);
    let color = area.style_context().color(area.state_flags());
    let start = -std::f64::consts::FRAC_PI_2;
    let full = 2.0 * std::f64::consts::PI;

    cr.set_source_rgba(color.red(), color.green(), color.blue(), color.alpha() * 0.25);
    cr.arc(cx, cy, r, 0.0, full);
    let _ = cr.fill();

    cr.set_source_rgba(color.red(), color.green(), color.blue(), color.alpha());
    match MANAGER.with(|m| m.borrow().overall) {
        Some(fraction) => {
            if fraction > 0.0 {
                cr.move_to(cx, cy);
                cr.arc(cx, cy, r, start, start + full * fraction.min(1.0));
                cr.close_path();
                let _ = cr.fill();
            }
        }
        None => {
            let phase = (glib::monotonic_time() as f64 / 1_000_000.0) * full;
            cr.set_line_width(2.0);
            cr.arc(cx, cy, r - 1.0, phase, phase + full / 4.0);
            let _ = cr.stroke();
        }
    }
}

/// Mostra ou esconde os indicadores e atualiza o andamento e a dica.
fn update_indicators(jobs: &[Rc<Job>]) {
    let (mut done, mut total) = (0u64, 0u64);
    for job in jobs.iter().filter(|j| j.started()) {
        let t = job.progress.total.load(Ordering::Relaxed);
        if t > 0 {
            total += t;
            done += job.progress.done.load(Ordering::Relaxed).min(t);
        }
    }
    let overall = (total > 0).then(|| done as f64 / total as f64);

    let running = jobs.iter().filter(|j| j.running()).count();
    let waiting = jobs.iter().filter(|j| j.waiting()).count();
    let paused = jobs.iter().filter(|j| j.running() && j.progress.paused.load(Ordering::Relaxed)).count();
    let mut tip = trn!("{} operação em andamento", "{} operações em andamento", running);
    if let Some(f) = overall {
        tip.push_str(&format!(" ({:.0}%)", f * 100.0));
    }
    if paused > 0 {
        tip.push_str(&trn!(", {} pausada", ", {} pausadas", paused));
    }
    if waiting > 0 {
        tip.push_str(&tr!(", {} na fila", waiting));
    }
    tip.push_str(tr!("\nClique para ver as operações de arquivo"));

    let indicators = MANAGER.with(|m| {
        let mut m = m.borrow_mut();
        m.overall = overall;
        m.indicators.retain(|(i, _)| i.upgrade().is_some());
        m.indicators.clone()
    });
    // Como a janela: só aparece se algo estiver demorando (uma ida rápida
    // para a Lixeira não faz o botão piscar).
    let now = glib::monotonic_time();
    let visible = jobs.iter().any(|j| now - j.created > SHOW_AFTER);
    for (item, area) in indicators {
        let (Some(item), Some(area)) = (item.upgrade(), area.upgrade()) else { continue };
        if item.is_visible() != visible {
            item.set_visible(visible);
        }
        if visible {
            WidgetExt::set_tooltip_text(&item, Some(&tip));
            area.queue_draw();
        }
    }
}

// ----------------------------------------------------------------------
// Janela "Operações de arquivo"
// ----------------------------------------------------------------------

struct OpsWindow {
    window: gtk::Window,
    list: gtk::Box,
    rows: HashMap<u64, Row>,
    order: Vec<u64>,
}

struct Row {
    widget: gtk::Box,
    current: gtk::Label,
    bar: gtk::ProgressBar,
    detail: gtk::Label,
    pause: gtk::Button,
    up: gtk::Button,
    down: gtk::Button,
}

/// Cria, atualiza ou fecha a janela conforme as operações em andamento.
/// `force`: mostra mesmo que nada esteja demorando (pedido pelo usuário).
fn refresh_window(force: bool) {
    let (jobs, hidden, has_window) = MANAGER.with(|m| {
        let m = m.borrow();
        (m.jobs.clone(), m.hidden, m.window.is_some())
    });
    update_indicators(&jobs);

    if jobs.is_empty() {
        if let Some(w) = MANAGER.with(|m| m.borrow_mut().window.take()) {
            // Não dá para usar close(): fechar pelo X só esconde (delete-event).
            unsafe { w.window.destroy() };
            keep_questions_on_top();
        }
        return;
    }

    if !has_window {
        let now = glib::monotonic_time();
        let slow = jobs.iter().any(|j| now - j.created > SHOW_AFTER);
        if hidden || !(slow || force) {
            return;
        }
        // (Uma janela fechada, por exemplo refeita na troca de idioma, não serve.)
        let parent = jobs.iter().rev().find_map(|j| j.parent.clone().filter(|p| p.is_visible()));
        let w = OpsWindow::new(parent.as_ref());
        MANAGER.with(|m| m.borrow_mut().window = Some(w));
    }

    MANAGER.with(|m| {
        let mut m = m.borrow_mut();
        let Some(w) = m.window.as_mut() else { return };
        w.sync(&jobs);
        if force {
            w.window.show();
            w.window.present();
        } else if !hidden && !w.window.is_visible() {
            w.window.show();
        }
    });
    keep_questions_on_top();
}

/// Refaz a janela de operações depois da troca de idioma (as operações
/// continuam; só os textos mudam).
pub fn relabel() {
    if let Some(w) = MANAGER.with(|m| m.borrow_mut().window.take()) {
        let visible = w.window.is_visible();
        unsafe { w.window.destroy() };
        if visible {
            refresh_window(true);
            return;
        }
    }
    refresh_window(false);
}

/// Registra uma pergunta aberta durante uma operação (ex.: "Item já
/// existe"), para ela ficar na frente da janela de operações.
pub fn register_question(dialog: &gtk::Window, parent: Option<&gtk::Window>) {
    MANAGER.with(|m| {
        let mut m = m.borrow_mut();
        m.questions.retain(|(d, _)| d.upgrade().is_some());
        m.questions.push((dialog.downgrade(), parent.map(|p| p.downgrade())));
    });
    keep_questions_on_top();
}

/// Com a janela de operações visível, as perguntas ficam "presas" a ela
/// (e por isso sempre na frente dela); escondida, voltam para a janela que
/// as pediu.
fn keep_questions_on_top() {
    let (ops, questions) = MANAGER.with(|m| {
        let mut m = m.borrow_mut();
        m.questions.retain(|(d, _)| d.upgrade().is_some());
        let ops = m.window.as_ref().map(|w| w.window.clone()).filter(|w| w.is_visible());
        (ops, m.questions.clone())
    });
    for (dialog, original) in questions {
        let Some(dialog) = dialog.upgrade() else { continue };
        let wanted = ops.clone().or_else(|| original.and_then(|o| o.upgrade()));
        if dialog.transient_for() != wanted {
            dialog.set_transient_for(wanted.as_ref());
            if dialog.is_visible() {
                dialog.present();
            }
        }
    }
}

impl OpsWindow {
    fn new(parent: Option<&gtk::Window>) -> Self {
        let window = gtk::Window::new(gtk::WindowType::Toplevel);
        window.set_title(tr!("Operações de arquivo"));
        window.set_transient_for(parent);
        window.set_type_hint(gdk::WindowTypeHint::Dialog);
        // Altura confortável já na abertura: a janela aparece antes das
        // operações entrarem e, sem isto, abria na altura mínima.
        window.set_default_size(480, 230);
        window.set_icon_name(Some("system-file-manager"));
        // Fechar não cancela nada: só esconde.
        window.connect_delete_event(|w, _| {
            w.hide();
            MANAGER.with(|m| m.borrow_mut().hidden = true);
            keep_questions_on_top();
            glib::Propagation::Stop
        });

        let vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);

        let list = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroll.set_propagate_natural_height(true);
        scroll.set_max_content_height(460);
        scroll.add(&list);
        vbox.pack_start(&scroll, true, true, 0);

        vbox.pack_start(&gtk::Separator::new(gtk::Orientation::Horizontal), false, false, 0);

        // Limite de velocidade (vale para todas as operações).
        let bottom = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        bottom.set_margin_top(10);
        bottom.set_margin_bottom(10);
        bottom.set_margin_start(14);
        bottom.set_margin_end(14);
        let label = gtk::Label::new(Some(tr!("Limite de velocidade:")));
        label.style_context().add_class("dim-label");
        let combo = gtk::ComboBoxText::new();
        for limit in LIMITS {
            let text = if limit == 0 { tr!("Sem limite").to_string() } else { tr!("{}/s", util::format_size(limit)) };
            combo.append(Some(&limit.to_string()), &text);
        }
        let current = SPEED_LIMIT.load(Ordering::Relaxed);
        if !combo.set_active_id(Some(&current.to_string())) {
            combo.set_active(Some(0));
        }
        combo.connect_changed(|c| {
            if let Some(limit) = c.active_id().and_then(|id| id.parse::<u64>().ok()) {
                set_limit(limit);
            }
        });
        bottom.pack_start(&label, false, false, 0);
        bottom.pack_start(&combo, false, false, 0);
        vbox.pack_start(&bottom, false, false, 0);

        window.add(&vbox);
        window.show_all();
        Self { window, list, rows: HashMap::new(), order: Vec::new() }
    }

    /// Acerta as linhas (uma por operação, na ordem da fila) e os números.
    fn sync(&mut self, jobs: &[Rc<Job>]) {
        let ids: Vec<u64> = jobs.iter().map(|j| j.id).collect();
        if ids != self.order {
            for child in self.list.children() {
                self.list.remove(&child);
            }
            self.rows.retain(|id, _| ids.contains(id));
            for (i, job) in jobs.iter().enumerate() {
                if i > 0 {
                    self.list.pack_start(&gtk::Separator::new(gtk::Orientation::Horizontal), false, false, 0);
                }
                let row = self.rows.entry(job.id).or_insert_with(|| Row::new(job));
                self.list.pack_start(&row.widget, false, false, 0);
            }
            self.list.show_all();
            self.order = ids;
        }

        let waiting: Vec<u64> = jobs.iter().filter(|j| j.queued && j.waiting()).map(|j| j.id).collect();
        let now = glib::monotonic_time();
        for job in jobs {
            if let Some(row) = self.rows.get(&job.id) {
                let pos = waiting.iter().position(|&id| id == job.id);
                row.update(job, now, pos, waiting.len());
            }
        }
    }
}

fn icon_button(icon: &str, tooltip: &str) -> gtk::Button {
    let b = gtk::Button::from_icon_name(Some(icon), gtk::IconSize::Button);
    b.set_tooltip_text(Some(tooltip));
    b.set_relief(gtk::ReliefStyle::None);
    b.set_valign(gtk::Align::Center);
    b
}

impl Row {
    fn new(job: &Job) -> Self {
        let widget = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        widget.set_margin_top(12);
        widget.set_margin_bottom(12);
        widget.set_margin_start(14);
        widget.set_margin_end(8);

        let text = gtk::Box::new(gtk::Orientation::Vertical, 6);
        let heading = gtk::Label::new(None);
        heading.set_markup(&format!("<b>{}</b>", glib::markup_escape_text(&job.title)));
        heading.set_xalign(0.0);
        heading.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        let current = gtk::Label::new(None);
        current.set_xalign(0.0);
        current.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        current.style_context().add_class("dim-label");
        let bar = gtk::ProgressBar::new();
        let detail = gtk::Label::new(None);
        detail.set_xalign(0.0);
        detail.style_context().add_class("dim-label");
        text.pack_start(&heading, false, false, 0);
        text.pack_start(&current, false, false, 0);
        text.pack_start(&bar, false, false, 0);
        text.pack_start(&detail, false, false, 0);
        widget.pack_start(&text, true, true, 0);

        let up = icon_button("go-up-symbolic", tr!("Subir na fila"));
        let down = icon_button("go-down-symbolic", tr!("Descer na fila"));
        let pause = icon_button("media-playback-pause-symbolic", tr!("Pausar"));
        let stop = icon_button("process-stop-symbolic", tr!("Cancelar"));
        let id = job.id;
        up.connect_clicked(move |_| move_in_queue(id, true));
        down.connect_clicked(move |_| move_in_queue(id, false));
        pause.connect_clicked(move |_| toggle_pause(id));
        stop.connect_clicked(move |b| {
            b.set_sensitive(false);
            cancel(id);
        });
        for b in [&up, &down, &pause, &stop] {
            widget.pack_start(b, false, false, 0);
        }
        up.set_no_show_all(true);
        down.set_no_show_all(true);
        pause.set_no_show_all(true);

        Self { widget, current, bar, detail, pause, up, down }
    }

    /// `queue_pos`: posição entre as que esperam na fila (se esperar).
    fn update(&self, job: &Job, now: i64, queue_pos: Option<usize>, queue_len: usize) {
        let p = &job.progress;
        let total = p.total.load(Ordering::Relaxed);
        let done = p.done.load(Ordering::Relaxed);
        let paused = p.paused.load(Ordering::Relaxed);
        let cancelling = job.cancellable.is_cancelled();

        if let Some(pos) = queue_pos {
            self.up.set_visible(true);
            self.down.set_visible(true);
            self.up.set_sensitive(pos > 0);
            self.down.set_sensitive(pos + 1 < queue_len);
            self.pause.set_visible(false);
            self.current.set_text("");
            self.bar.set_fraction(0.0);
            self.detail.set_text(if pos == 0 { tr!("Na fila: é a próxima") } else { tr!("Na fila") });
            return;
        }
        self.up.set_visible(false);
        self.down.set_visible(false);
        self.pause.set_visible(job.running() && !cancelling);

        let (icon, tip) = if paused {
            ("media-playback-start-symbolic", tr!("Continuar"))
        } else {
            ("media-playback-pause-symbolic", tr!("Pausar"))
        };
        self.pause.set_image(Some(&gtk::Image::from_icon_name(Some(icon), gtk::IconSize::Button)));
        self.pause.set_tooltip_text(Some(tip));

        self.current.set_text(&p.current.lock().unwrap());

        // Velocidade: média dos últimos 3 segundos.
        let speed = {
            let mut samples = job.samples.borrow_mut();
            if !paused {
                samples.push_back((now, done));
            }
            while samples.len() > 2 && now - samples.front().map(|s| s.0).unwrap_or(now) > 3_000_000 {
                samples.pop_front();
            }
            match (samples.front(), samples.back()) {
                (Some(&(t0, d0)), Some(&(t1, d1))) if t1 - t0 >= 500_000 && d1 >= d0 => {
                    Some((d1 - d0) as f64 / ((t1 - t0) as f64 / 1_000_000.0))
                }
                _ => None,
            }
        };

        if total > 0 {
            let done = done.min(total);
            self.bar.set_fraction(done as f64 / total as f64);
            let mut text = tr!("{} de {}", util::format_size(done), util::format_size(total));
            if cancelling {
                text = tr!("Cancelando…").to_string();
            } else if paused {
                text = tr!("Pausado: {}", text);
            } else if let Some(speed) = speed.filter(|s| *s >= 1.0) {
                text.push_str(&format!(" · {}", tr!("{}/s", util::format_size(speed as u64))));
                let left = (total - done) as f64 / speed;
                text.push_str(&format!(" · {}", remaining_text(left)));
            }
            self.detail.set_text(&text);
        } else {
            if !paused {
                self.bar.pulse();
            }
            self.detail.set_text(if cancelling {
                tr!("Cancelando…")
            } else if paused {
                tr!("Pausado")
            } else {
                ""
            });
        }
    }
}

/// "faltam 5 s", "faltam 3 min", "faltam 1 h 20 min".
fn remaining_text(seconds: f64) -> String {
    let s = seconds.ceil().max(1.0) as u64;
    if s < 60 {
        tr!("faltam {} s", s)
    } else if s < 3600 {
        tr!("faltam {} min", s.div_ceil(60))
    } else {
        tr!("faltam {} h {} min", s / 3600, (s % 3600) / 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remaining() {
        assert_eq!(remaining_text(0.2), "faltam 1 s");
        assert_eq!(remaining_text(59.0), "faltam 59 s");
        assert_eq!(remaining_text(61.0), "faltam 2 min");
        assert_eq!(remaining_text(4800.0), "faltam 1 h 20 min");
    }

    fn item(name: &str) -> (gio::File, gio::File) {
        let f = gio::File::for_path(format!("/tmp/{name}"));
        (f.clone(), f)
    }

    const PANIC_MESSAGE: &str = "A operação parou por um erro interno inesperado.";

    /// Operação normal: termina, sem erro extra, com os resultados dela.
    #[test]
    fn normal_work_is_unchanged() {
        let p = Progress::default();
        let c = gio::Cancellable::new();
        run_work(Box::new(|p, _| p.results.lock().unwrap().push(item("a"))), &p, &c);
        assert!(p.finished.load(Ordering::SeqCst));
        assert!(p.errors.lock().unwrap().is_empty());
        assert_eq!(p.results.lock().unwrap().len(), 1);
    }

    /// Operação cancelada: termina normalmente, sem mensagem de erro.
    #[test]
    fn cancelled_work_finishes_without_error() {
        let p = Progress::default();
        let c = gio::Cancellable::new();
        c.cancel();
        run_work(
            Box::new(|p, c| {
                if !c.is_cancelled() {
                    p.results.lock().unwrap().push(item("a"));
                }
            }),
            &p,
            &c,
        );
        assert!(p.finished.load(Ordering::SeqCst));
        assert!(p.errors.lock().unwrap().is_empty());
        assert!(p.results.lock().unwrap().is_empty());
    }

    /// O bug: um panic no meio deixava a operação para sempre "em
    /// andamento". Agora ela termina, com o erro, e o que foi feito antes
    /// continua registrado.
    #[test]
    fn panic_finishes_the_job_with_an_error() {
        let p = Progress::default();
        let c = gio::Cancellable::new();
        run_work(
            Box::new(|p, _| {
                p.results.lock().unwrap().push(item("feito-antes"));
                p.errors.lock().unwrap().push("um erro comum, de antes".into());
                panic!("falha simulada");
            }),
            &p,
            &c,
        );
        assert!(p.finished.load(Ordering::SeqCst));
        let errors = p.errors.lock().unwrap().clone();
        assert_eq!(errors, vec!["um erro comum, de antes".to_string(), PANIC_MESSAGE.to_string()]);
        assert_eq!(p.results.lock().unwrap().len(), 1);
    }

    /// Panic segurando as travas do andamento: depois, a interface consegue
    /// ler tudo (`lock().unwrap()` não cai) e a pausa não fica presa.
    #[test]
    fn panic_while_holding_locks_does_not_poison_them() {
        let p = Progress::default();
        let c = gio::Cancellable::new();
        run_work(
            Box::new(|p, _| {
                p.paused.store(true, Ordering::Relaxed);
                let _current = p.current.lock().unwrap();
                let _results = p.results.lock().unwrap();
                let _merged = p.merged.lock().unwrap();
                let _denied = p.denied.lock().unwrap();
                let _pace = p.pace.lock().unwrap();
                let mut errors = p.errors.lock().unwrap();
                errors.push("antes".into());
                panic!("falha simulada segurando as travas");
            }),
            &p,
            &c,
        );
        assert!(p.finished.load(Ordering::SeqCst));
        assert!(!p.paused.load(Ordering::Relaxed));
        for poisoned in [
            p.current.is_poisoned(),
            p.errors.is_poisoned(),
            p.results.is_poisoned(),
            p.merged.is_poisoned(),
            p.denied.is_poisoned(),
            p.pace.is_poisoned(),
        ] {
            assert!(!poisoned);
        }
        // Do jeito que a interface lê (sem tratar envenenamento).
        assert_eq!(*p.errors.lock().unwrap(), vec!["antes".to_string(), PANIC_MESSAGE.to_string()]);
        let _ = p.current.lock().unwrap().clone();
        let _ = p.results.lock().unwrap().len();
        p.checkpoint(&c); // a pausa e o limite de velocidade seguem funcionando
    }

    #[test]
    fn pause_and_cancel_do_not_block() {
        let p = Progress::default();
        let c = gio::Cancellable::new();
        p.paused.store(true, Ordering::Relaxed);
        c.cancel();
        p.checkpoint(&c); // cancelado: volta mesmo pausado
    }

    #[test]
    fn speed_limit_slows_down() {
        let p = Progress::default();
        let c = gio::Cancellable::new();
        SPEED_LIMIT.store(10_000_000, Ordering::Relaxed);
        p.checkpoint(&c); // marca o início
        p.done.store(2_000_000, Ordering::Relaxed); // 2 MB a 10 MB/s = 0,2 s
        let start = Instant::now();
        p.checkpoint(&c);
        SPEED_LIMIT.store(0, Ordering::Relaxed);
        assert!(start.elapsed() >= Duration::from_millis(150));
    }
}
