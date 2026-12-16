//! "Conectar a Servidor" (Ctrl+K): abre compartilhamentos
//! do Windows (smb://), servidores SSH (sftp://), FTP e WebDAV usando o GIO
//! (o mesmo sistema que o Nemo usa). A senha é pedida pela janela padrão do
//! sistema, que pode guardá-la no chaveiro.
//!
//! A conexão nunca prende a janela: dá para cancelar a qualquer momento e,
//! se o servidor ficar mudo, ela desiste sozinha depois de um tempo. Quando
//! falha, a mensagem diz o que faltou e como resolver (ex.: chave SSH).

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use gtk::{gio, glib};

use crate::install_hint;
use crate::settings;

/// Tempo sem resposta do servidor até desistir. Não conta o tempo em que a
/// janela de senha ou de "confirmar identidade" está aberta esperando você.
const TIMEOUT: Duration = Duration::from_secs(30);

/// Última pergunta que o sistema fez durante a conexão.
#[derive(Clone, Copy, PartialEq)]
enum Prompt {
    None,
    HostKey,
    Password,
    Other,
}

/// Uma tentativa de conexão em andamento.
struct Attempt {
    cancellable: gio::Cancellable,
    op: gtk::MountOperation,
    finished: Cell<bool>,
    waiting_user: Cell<bool>,
    last_activity: Cell<Instant>,
    last_prompt: Cell<Prompt>,
}

/// Como a tentativa terminou.
enum Outcome {
    Ok,
    Error(glib::Error),
    TimedOut,
    Cancelled,
    /// Mensagem já pronta (markup).
    Message(String),
}

/// Partes do endereço, para montar dicas com os dados reais.
struct Target {
    scheme: String,
    user: Option<String>,
    host: String,
    port: Option<String>,
}

impl Target {
    fn parse(uri: &str) -> Target {
        let (scheme, rest) = uri.split_once("://").unwrap_or(("", uri));
        let authority = rest.split('/').next().unwrap_or("");
        let (user, hostport) = match authority.rsplit_once('@') {
            Some((u, h)) => (Some(u.split(':').next().unwrap_or(u).to_string()).filter(|u| !u.is_empty()), h),
            None => (None, authority),
        };
        let (host, port) = if let Some(stripped) = hostport.strip_prefix('[') {
            // IPv6: [::1]:22
            let (h, after) = stripped.split_once(']').unwrap_or((stripped, ""));
            (h.to_string(), after.strip_prefix(':').map(str::to_string))
        } else {
            match hostport.rsplit_once(':') {
                Some((h, p)) => (h.to_string(), Some(p.to_string())),
                None => (hostport.to_string(), None),
            }
        };
        Target { scheme: scheme.to_ascii_lowercase(), user, host, port: port.filter(|p| !p.is_empty()) }
    }

    fn is_ssh(&self) -> bool {
        matches!(self.scheme.as_str(), "sftp" | "ssh")
    }

    /// "usuario@servidor" para usar em comandos do terminal.
    fn ssh_dest(&self) -> String {
        let user = self.user.clone().unwrap_or_else(|| tr!("usuario").into());
        let host = if self.host.is_empty() { tr!("servidor") } else { &self.host };
        format!("{user}@{host}")
    }

    /// " -p 65002" quando a porta não é a padrão.
    fn ssh_port_flag(&self) -> String {
        match &self.port {
            Some(p) if p != "22" => format!(" -p {p}"),
            _ => String::new(),
        }
    }
}

/// Mostra a janela. Ao conectar, chama `on_connected` com a pasta do servidor.
pub fn show(parent: &gtk::ApplicationWindow, on_connected: impl Fn(gio::File) + 'static) {
    let dialog = gtk::Dialog::with_buttons(
        Some(tr!("Conectar a Servidor")),
        Some(parent),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        &[(tr!("Cancelar"), gtk::ResponseType::Cancel), (tr!("Conectar"), gtk::ResponseType::Accept)],
    );
    dialog.set_default_response(gtk::ResponseType::Accept);
    dialog.set_default_size(520, -1);

    let area = dialog.content_area();
    area.set_spacing(8);
    area.set_margin_top(12);
    area.set_margin_bottom(12);
    area.set_margin_start(12);
    area.set_margin_end(12);

    let label = gtk::Label::new(Some(tr!("Endereço do servidor:")));
    label.set_xalign(0.0);
    area.pack_start(&label, false, false, 0);

    let entry = gtk::Entry::new();
    entry.set_placeholder_text(Some(tr!("smb://computador/compartilhamento")));
    entry.set_activates_default(true);
    area.pack_start(&entry, false, false, 0);

    let help = gtk::Label::new(Some(tr!(
        "Exemplos: smb://computador/pasta (Windows), sftp://usuario@servidor (SSH), \
         sftp://usuario@servidor:2222 (SSH em outra porta), ftp://servidor, dav://servidor/pasta"
    )));
    help.set_xalign(0.0);
    help.set_line_wrap(true);
    help.style_context().add_class("dim-label");
    area.pack_start(&help, false, false, 0);

    // Ajuda fixa sobre chave SSH (fechada por padrão).
    let key_help = gtk::Expander::new(Some(tr!("Como entrar com chave SSH (sem senha)")));
    let key_text = gtk::Label::new(None);
    key_text.set_markup(&ssh_key_help(&Target::parse(tr!("sftp://usuario@servidor"))));
    key_text.set_xalign(0.0);
    key_text.set_line_wrap(true);
    key_text.set_selectable(true);
    key_text.set_margin_start(12);
    key_text.set_margin_top(4);
    key_help.add(&key_text);
    area.pack_start(&key_help, false, false, 0);

    // Servidores usados antes.
    let recent = settings::load_recent_servers();
    if !recent.is_empty() {
        let title = gtk::Label::new(None);
        title.set_markup(tr!("<b>Servidores recentes</b>"));
        title.set_xalign(0.0);
        title.set_margin_top(8);
        area.pack_start(&title, false, false, 0);
        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::Single);
        let frame = gtk::Frame::new(None);
        frame.add(&list);
        for uri in &recent {
            let row = gtk::Label::new(Some(uri));
            row.set_xalign(0.0);
            row.set_margin_start(8);
            row.set_margin_top(4);
            row.set_margin_bottom(4);
            list.add(&row);
        }
        let e = entry.clone();
        let r = recent.clone();
        list.connect_row_selected(move |_, row| {
            if let Some(row) = row {
                if let Some(uri) = r.get(row.index() as usize) {
                    e.set_text(uri);
                }
            }
        });
        let d = dialog.clone();
        list.connect_row_activated(move |_, _| d.response(gtk::ResponseType::Accept));
        area.pack_start(&frame, false, false, 0);
    }

    // "Conectando…" e mensagens de erro (selecionáveis, para copiar comandos).
    let status_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let spinner = gtk::Spinner::new();
    spinner.set_valign(gtk::Align::Start);
    let status = gtk::Label::new(None);
    status.set_xalign(0.0);
    status.set_line_wrap(true);
    status.set_selectable(true);
    status.set_max_width_chars(70);
    status_box.pack_start(&spinner, false, false, 0);
    status_box.pack_start(&status, true, true, 0);
    area.pack_start(&status_box, false, false, 4);

    let current: Rc<RefCell<Option<Rc<Attempt>>>> = Rc::new(RefCell::new(None));
    let on_connected = Rc::new(on_connected);

    // Termina a tentativa (uma única vez) e mostra o resultado.
    let finish: Rc<dyn Fn(&Rc<Attempt>, Outcome, &str)> = {
        let (d, spinner, status, current, on_connected) =
            (dialog.clone(), spinner.clone(), status.clone(), current.clone(), on_connected.clone());
        Rc::new(move |attempt: &Rc<Attempt>, outcome: Outcome, uri: &str| {
            if attempt.finished.replace(true) {
                return;
            }
            current.replace(None);
            spinner.stop();
            d.set_response_sensitive(gtk::ResponseType::Accept, true);
            let target = Target::parse(uri);
            let msg = match outcome {
                Outcome::Ok => {
                    status.set_text("");
                    settings::add_recent_server(uri);
                    d.close();
                    on_connected(gio::File::for_uri(uri));
                    return;
                }
                Outcome::Cancelled => tr!("Conexão cancelada.").to_string(),
                Outcome::Message(m) => m,
                Outcome::TimedOut => timeout_message(&target),
                Outcome::Error(e) if e.matches(gio::IOErrorEnum::AlreadyMounted) => {
                    status.set_text("");
                    settings::add_recent_server(uri);
                    d.close();
                    on_connected(gio::File::for_uri(uri));
                    return;
                }
                Outcome::Error(e) => explain(&e, &target, attempt.last_prompt.get()),
            };
            status.set_markup(&msg);
        })
    };

    let entry_c = entry.clone();
    let (spinner_c, status_c, current_c, finish_c) = (spinner.clone(), status.clone(), current.clone(), finish.clone());
    dialog.connect_response(move |d, response| {
        // Cancelar com conexão em andamento: interrompe, mas mantém a janela.
        if response != gtk::ResponseType::Accept {
            let running = current_c.borrow().clone();
            if let Some(attempt) = running {
                cancel_attempt(&attempt);
                finish_c(&attempt, Outcome::Cancelled, "");
                if response == gtk::ResponseType::Cancel {
                    return;
                }
            }
            d.close();
            return;
        }
        if current_c.borrow().is_some() {
            return; // já conectando
        }
        let text = entry_c.text().trim().to_string();
        if text.is_empty() {
            status_c.set_text(tr!("Digite o endereço do servidor."));
            return;
        }
        // Sem "protocolo://", supõe compartilhamento do Windows (smb).
        let uri = if text.contains("://") { text } else { format!("smb://{text}") };
        let target = Target::parse(&uri);
        if target.host.is_empty() {
            status_c.set_markup(tr!("Endereço incompleto: falta o nome ou IP do servidor.\nEx.: <tt>sftp://usuario@servidor</tt>"));
            return;
        }

        let file = gio::File::for_uri(&uri);
        let attempt = Rc::new(Attempt {
            cancellable: gio::Cancellable::new(),
            op: gtk::MountOperation::new(Some(d)),
            finished: Cell::new(false),
            waiting_user: Cell::new(false),
            last_activity: Cell::new(Instant::now()),
            last_prompt: Cell::new(Prompt::None),
        });
        watch_prompts(&attempt);
        current_c.replace(Some(attempt.clone()));

        spinner_c.start();
        let mut msg = String::from(tr!("Conectando…"));
        if target.is_ssh() && target.user.is_none() {
            msg.push_str(&tr!(
                "\nAviso: sem usuário no endereço, será usado o seu usuário local ({}). \
                 Se o servidor usar outro, escreva sftp://usuario@{}",
                glib::user_name().to_string_lossy(),
                target.host
            ));
        }
        status_c.set_text(&msg);
        d.set_response_sensitive(gtk::ResponseType::Accept, false);

        // Relógio: desiste se o servidor ficar mudo (sem contar o tempo das perguntas).
        {
            let (attempt, finish, uri) = (attempt.clone(), finish_c.clone(), uri.clone());
            glib::timeout_add_local(Duration::from_millis(500), move || {
                if attempt.finished.get() {
                    return glib::ControlFlow::Break;
                }
                if !attempt.waiting_user.get() && attempt.last_activity.get().elapsed() > TIMEOUT {
                    cancel_attempt(&attempt);
                    finish(&attempt, Outcome::TimedOut, &uri);
                    return glib::ControlFlow::Break;
                }
                glib::ControlFlow::Continue
            });
        }

        let (finish, d) = (finish_c.clone(), d.clone());
        glib::MainContext::default().spawn_local(async move {
            // SSH: confere a identidade do servidor aqui mesmo, antes do GIO.
            // A pergunta do gvfs ("Efetuar login mesmo assim") falha em alguns
            // sistemas; já com o servidor em ~/.ssh/known_hosts ela nem aparece.
            if target.is_ssh() {
                if let Err(msg) = ensure_known_host(&attempt, &target, &d).await {
                    finish(&attempt, msg, &uri);
                    return;
                }
                if attempt.finished.get() {
                    return;
                }
                attempt.last_activity.set(Instant::now());
            }
            let (a, uri2) = (attempt.clone(), uri.clone());
            file.mount_enclosing_volume(
                gio::MountMountFlags::NONE,
                Some(&attempt.op),
                Some(&attempt.cancellable),
                move |result| {
                    let outcome = match result {
                        Ok(()) => Outcome::Ok,
                        Err(e) if e.matches(gio::IOErrorEnum::Cancelled) => Outcome::Cancelled,
                        Err(e) => Outcome::Error(e),
                    };
                    finish(&a, outcome, &uri2);
                },
            );
        });
    });

    // Fechar a janela no meio da conexão também a interrompe.
    dialog.connect_destroy(move |_| {
        let running = current.borrow_mut().take();
        if let Some(attempt) = running {
            attempt.finished.set(true);
            cancel_attempt(&attempt);
        }
    });

    dialog.show_all();
}

/// Anota quando o sistema está esperando você responder (senha, identidade),
/// para o relógio não correr nessa hora.
fn watch_prompts(attempt: &Rc<Attempt>) {
    let a = Rc::downgrade(attempt);
    attempt.op.connect_local("ask-question", false, move |args| {
        if let Some(a) = a.upgrade() {
            let text = args.get(1).and_then(|v| v.get::<String>().ok()).unwrap_or_default().to_lowercase();
            let host_key = ["identit", "fingerprint", "authenticity", "autenticidade", "sha256:", "known_hosts"]
                .iter()
                .any(|k| text.contains(k));
            a.last_prompt.set(if host_key { Prompt::HostKey } else { Prompt::Other });
            a.waiting_user.set(true);
        }
        None
    });
    let a = Rc::downgrade(attempt);
    attempt.op.connect_ask_password(move |_, _, _, _, _| {
        if let Some(a) = a.upgrade() {
            a.last_prompt.set(Prompt::Password);
            a.waiting_user.set(true);
        }
    });
    let a = Rc::downgrade(attempt);
    attempt.op.connect_reply(move |_, _| {
        if let Some(a) = a.upgrade() {
            a.waiting_user.set(false);
            a.last_activity.set(Instant::now());
        }
    });
}

/// Roda um programa sem travar a janela. Devolve (deu certo?, saída, erros).
async fn run(argv: &[&str], stdin: Option<String>) -> Result<(bool, String, String), glib::Error> {
    let args: Vec<&std::ffi::OsStr> = argv.iter().map(std::ffi::OsStr::new).collect();
    let mut flags = gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_PIPE;
    flags |= if stdin.is_some() { gio::SubprocessFlags::STDIN_PIPE } else { gio::SubprocessFlags::STDIN_INHERIT };
    let p = gio::Subprocess::newv(&args, flags)?;
    let (out, err) = p.communicate_utf8_future(stdin).await?;
    Ok((
        p.is_successful(),
        out.map(|s| s.to_string()).unwrap_or_default(),
        err.map(|s| s.to_string()).unwrap_or_default(),
    ))
}

fn expand_home(path: &str) -> std::path::PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => glib::home_dir().join(rest),
        None => std::path::PathBuf::from(path),
    }
}

/// Garante que o servidor SSH já está em ~/.ssh/known_hosts. Se não está,
/// busca a identidade dele, mostra a impressão digital e, se você confiar,
/// guarda (o mesmo que responder "yes" no terminal).
async fn ensure_known_host(a: &Rc<Attempt>, t: &Target, parent: &gtk::Dialog) -> Result<(), Outcome> {
    // Resolve apelidos e portas do ~/.ssh/config, como o próprio ssh faria.
    let mut argv = vec!["ssh", "-G"];
    if let Some(p) = &t.port {
        argv.extend(["-p", p.as_str()]);
    }
    argv.push(&t.host);
    let config = match run(&argv, None).await {
        Ok((true, out, _)) => out,
        Ok((false, _, err)) => {
            return Err(Outcome::Message(tr!(
                "<b>O endereço SSH é inválido.</b>\n<small>{}</small>",
                esc(err.trim())
            )))
        }
        Err(_) => {
            return Err(Outcome::Message(match install_hint::command(install_hint::Need::Ssh) {
                Some(cmd) => tr!(
                    "<b>O programa <tt>ssh</tt> não foi encontrado.</b>\n\
                     Instale-o com: <tt>{}</tt>",
                    esc(&cmd)
                ),
                None => tr!(
                    "<b>O programa <tt>ssh</tt> não foi encontrado.</b>\n\
                     Instale o cliente OpenSSH pelo gerenciador de pacotes do sistema."
                )
                .into(),
            }))
        }
    };
    let get = |key: &str| {
        config.lines().find_map(|l| {
            let (k, v) = l.split_once(' ')?;
            (k == key).then(|| v.trim().to_string())
        })
    };
    if get("hostkeyalias").is_some_and(|v| v != "none") {
        return Ok(()); // configuração avançada: deixa o próprio ssh decidir
    }
    let host = get("hostname").unwrap_or_else(|| t.host.clone());
    let port = get("port").unwrap_or_else(|| "22".into());
    let host_ref = if port == "22" { host.clone() } else { format!("[{host}]:{port}") };
    let files: Vec<String> = get("userknownhostsfile")
        .unwrap_or_else(|| "~/.ssh/known_hosts".into())
        .split_whitespace()
        .map(|f| expand_home(f).to_string_lossy().into_owned())
        .collect();

    // Já conhecido?
    for f in files.iter().map(String::as_str).chain(["/etc/ssh/ssh_known_hosts"]) {
        if std::path::Path::new(f).exists() {
            if let Ok((true, _, _)) = run(&["ssh-keygen", "-F", &host_ref, "-f", f], None).await {
                return Ok(());
            }
        }
    }
    if a.finished.get() {
        return Err(Outcome::Cancelled);
    }

    // Busca a identidade do servidor.
    let scan = match run(&["ssh-keyscan", "-H", "-T", "10", "-p", &port, &host], None).await {
        Ok((_, out, _)) => out,
        Err(_) => return Ok(()), // sem ssh-keyscan: deixa o gvfs perguntar
    };
    if a.finished.get() {
        return Err(Outcome::Cancelled);
    }
    let lines: Vec<&str> = scan.lines().filter(|l| !l.trim().is_empty() && !l.starts_with('#')).collect();
    if lines.is_empty() {
        return Err(Outcome::Message(tr!(
            "<b>O servidor <tt>{}</tt> não respondeu na porta {}.</b>\n\
             • Confira o endereço e a porta (o SSH usa a 22; para outra escreva \
             <tt>sftp://usuario@servidor:PORTA</tt>).\n\
             • Verifique sua internet/VPN e firewall.",
            esc(&host),
            esc(&port)
        )));
    }
    let fingerprints = match run(&["ssh-keygen", "-lf", "-"], Some(lines.join("\n") + "\n")).await {
        Ok((_, out, _)) => out
            .lines()
            .filter_map(|l| {
                let fp = l.split_whitespace().find(|w| w.starts_with("SHA256:"))?;
                let kind = l.rsplit_once('(').map(|(_, k)| k.trim_end_matches(')')).unwrap_or("");
                Some(format!("{kind}: {fp}"))
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Err(_) => String::new(),
    };

    // Pergunta se confia.
    a.waiting_user.set(true);
    let ask = gtk::MessageDialog::new(
        Some(parent),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        gtk::MessageType::Question,
        gtk::ButtonsType::None,
        tr!("Primeira conexão com este servidor"),
    );
    ask.set_secondary_use_markup(true);
    ask.set_secondary_text(Some(&tr!(
        "O computador ainda não conhece <tt>{}</tt>.\n\
         Esta é a identidade que ele enviou:\n\n<tt>{}</tt>\n\n\
         Se o servidor é seu ou da sua hospedagem, pode confiar. Para ter certeza \
         absoluta, compare com a impressão digital informada pelo administrador.\n\
         Ela será guardada em <tt>~/.ssh/known_hosts</tt> e a pergunta não volta.",
        esc(&host_ref),
        esc(&fingerprints)
    )));
    ask.add_button(tr!("Cancelar"), gtk::ResponseType::Cancel);
    ask.add_button(tr!("Confiar e conectar"), gtk::ResponseType::Accept);
    ask.set_default_response(gtk::ResponseType::Accept);
    let answer = ask.run_future().await;
    ask.close();
    a.waiting_user.set(false);
    if answer != gtk::ResponseType::Accept {
        return Err(Outcome::Message(
            tr!("Conexão cancelada: a identidade do servidor não foi confirmada.").into(),
        ));
    }

    // Guarda no known_hosts (o mesmo que o ssh faz ao responder "yes").
    let path = std::path::PathBuf::from(files.first().cloned().unwrap_or_else(|| {
        glib::home_dir().join(".ssh/known_hosts").to_string_lossy().into_owned()
    }));
    let saved = (|| -> std::io::Result<()> {
        use std::io::Write;
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        if let Some(dir) = path.parent() {
            std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        }
        let mut f = std::fs::OpenOptions::new().create(true).append(true).mode(0o600).open(&path)?;
        for l in &lines {
            writeln!(f, "{l}")?;
        }
        Ok(())
    })();
    if let Err(e) = saved {
        return Err(Outcome::Message(tr!(
            "<b>Não foi possível guardar a identidade do servidor</b> em <tt>{}</tt>: {}\n\
             Confira as permissões da pasta <tt>~/.ssh</tt>.",
            esc(&path.to_string_lossy()),
            esc(&e.to_string())
        )));
    }
    Ok(())
}

/// Interrompe a conexão e fecha qualquer janela de pergunta que ficou aberta.
fn cancel_attempt(attempt: &Attempt) {
    attempt.cancellable.cancel();
    // O GtkMountOperation fecha a janela de senha/pergunta ao receber "aborted".
    attempt.op.emit_by_name::<()>("aborted", &[]);
}

fn esc(s: &str) -> String {
    glib::markup_escape_text(s).to_string()
}

fn timeout_message(t: &Target) -> String {
    let mut m = tr!(
        "<b>O servidor não respondeu em {} segundos.</b>\n\
         • Confira o endereço e a porta",
        TIMEOUT.as_secs()
    );
    if t.is_ssh() {
        m.push_str(&tr!(
            " (SSH usa a 22; para outra, escreva <tt>sftp://{}:PORTA</tt>)",
            esc(&t.ssh_dest())
        ));
    }
    m.push_str(tr!(".\n• Verifique sua internet/VPN e se um firewall não bloqueia a porta."));
    if t.is_ssh() {
        m.push_str(&tr!(
            "\n• Teste no terminal: <tt>ssh{} {}</tt>",
            esc(&t.ssh_port_flag()),
            esc(&t.ssh_dest())
        ));
    }
    m
}

// Trechos, em minúsculas, das mensagens do GVfs e do sistema, que vêm no
// idioma do Colunas (inglês, português, espanhol, alemão, francês, italiano,
// russo, chinês e japonês). Só servem quando o código do erro não diz a causa.
const HOST_KEY_CHANGED: &[&str] = &[
    "changed", "mudou", "alterad", "host key verification", "does not match",
    "verificación de la clave del servidor", "server-schlüssels fehlgeschlagen", "vérification de la clé de l’hôte",
    "verifica della chiave dell'host", "проверки сертификата узла", "主机密钥认证失败", "ホストの鍵を検証できません",
];
const LOGIN_REFUSED: &[&str] = &[
    "permission denied", "permissão negada", "authentication", "autentica", "too many", "login",
    "permiso denegado", "zugriff verweigert", "keine berechtigung", "accès refusé", "permission non accordée",
    "permesso negato", "доступ запрещён", "отказано в доступе", "权限不足", "权限不够", "権限がありません",
    "許可がありません", "authentifi", "аутентифи", "身份验证", "認証",
];
const HOST_NOT_FOUND: &[&str] = &[
    "not known", "could not resolve", "resolve", "desconhecido", "não encontrado",
    "servicio desconocido", "resolución del nombre", "error al resolver", "dienst ist nicht bekannt",
    "namensauflösung", "fehler beim auflösen", "service inconnu", "résolution du nom", "erreur de résolution",
    "servizio sconosciuto", "risoluzione del nome", "errore nel risolvere", "неизвестное имя", "разрешении имен",
    "ошибка разрешения", "名称或服务未知", "域名解析", "名前またはサービスが不明", "名前解決", "の解決中にエラー",
];
const CONNECTION_REFUSED: &[&str] = &[
    "refused", "recusad",
    "conexión rehusada", "verbindungsaufbau abgelehnt", "connexion refusée", "connessione rifiutata",
    "в соединении отказано", "连接被拒绝", "接続を拒否",
];
const UNREACHABLE: &[&str] = &[
    "timed out", "tempo esgotado", "unreachable", "inacessível", "no route",
    "expiró el tiempo", "ruta al servidor", "ruta hasta el", "red es inaccesible", "zeitüberschreitung",
    "wartezeit für die verbindung", "keine verbindung zum server", "keine route", "netzwerk ist nicht erreichbar",
    "délai d’attente expiré", "expiration du délai", "pas de route", "aucun chemin d'accès", "réseau n'est pas accessible",
    "tempo scaduto", "connessione scaduta", "nessun instradamento", "rete non è raggiungibile",
    "время ожидания", "нет маршрута", "сеть недоступна", "超时", "没有到主机的路由", "网络不可达",
    "タイムアウト", "ホストへの経路がありません", "ネットワークに届きません",
];
const NOT_SUPPORTED: &[&str] = &[
    "not supported", "não suportad", "não é suportad",
    "no soportada", "no está soportada", "nicht unterstützt", "pas pris en charge", "non prise en charge",
    "non supportée", "non supportata", "non è supportata", "не поддерживается", "неподдерживаемая", "不支持",
    "サポートしていな", "サポートされていな",
];

/// Traduz o erro do GIO em algo que diga o que falta e como resolver.
fn explain(e: &glib::Error, t: &Target, prompt: Prompt) -> String {
    let raw = e.message().to_string();
    let low = raw.to_lowercase();
    let has = |keys: &[&str]| keys.iter().any(|k| low.contains(k));
    let detail = tr!("\n<small>Detalhe do sistema: {}</small>", esc(&raw));
    let ssh_test = format!("<tt>ssh{} {}</tt>", esc(&t.ssh_port_flag()), esc(&t.ssh_dest()));

    // Você fechou a janela de pergunta/senha.
    if e.matches(gio::IOErrorEnum::FailedHandled) {
        return match prompt {
            Prompt::HostKey => tr!(
                "<b>Conexão cancelada: a identidade do servidor não foi confirmada.</b>\n\
                 Isso é normal na primeira conexão com um servidor. Se ele é seu (ou da sua \
                 hospedagem), clique em <b>Conectar</b> de novo e escolha \
                 <b>“Efetuar login mesmo assim”</b>. A identidade fica guardada em \
                 <tt>~/.ssh/known_hosts</tt> e a pergunta não volta.\n\
                 Para conferir antes, rode no terminal {} e compare a \
                 impressão digital (SHA256) com a informada pelo administrador.",
                ssh_test
            ),
            Prompt::Password => tr!("Login cancelado (a senha não foi informada).").to_string(),
            _ => tr!("Conexão cancelada.").to_string(),
        };
    }

    // Identidade do servidor mudou (possível troca de servidor... ou ataque).
    if t.is_ssh() && has(HOST_KEY_CHANGED) {
        let host_ref = match &t.port {
            Some(p) if p != "22" => format!("[{}]:{}", t.host, p),
            _ => t.host.clone(),
        };
        return tr!(
            "<b>A identidade do servidor é diferente da guardada.</b>\n\
             Se o servidor foi reinstalado ou trocado, apague a identidade antiga e conecte \
             de novo:\n<tt>ssh-keygen -R '{}'</tt>\n\
             Se você não esperava essa mudança, não continue e fale com o administrador.{}",
            esc(&host_ref),
            detail
        );
    }

    if e.matches(gio::IOErrorEnum::PermissionDenied)
        || has(LOGIN_REFUSED)
    {
        let mut m = String::from(tr!("<b>O servidor recusou o login.</b>\n"));
        if t.is_ssh() {
            if t.user.is_none() {
                m.push_str(&tr!(
                    "• Falta o usuário no endereço: foi usado <tt>{}</tt>. Escreva \
                     <tt>sftp://usuario@{}</tt>.\n",
                    esc(&glib::user_name().to_string_lossy()),
                    esc(&t.host)
                ));
            }
            m.push_str(tr!(
                "• Confira usuário e senha. Muitos servidores (e hospedagens) aceitam só \
                 <b>chave SSH</b>, sem senha.\n\n"
            ));
            m.push_str(&ssh_key_help(t));
        } else {
            m.push_str(tr!("Confira usuário, senha e domínio (em compartilhamentos do Windows, às vezes é preciso o nome do grupo/domínio)."));
        }
        m.push_str(&detail);
        return m;
    }

    if e.matches(gio::IOErrorEnum::HostNotFound) || has(HOST_NOT_FOUND) {
        return tr!(
            "<b>Servidor não encontrado:</b> <tt>{}</tt>\n\
             Confira se o nome ou IP está escrito certo e se você está na rede/VPN certa.{}",
            esc(&t.host),
            detail
        );
    }

    if e.matches(gio::IOErrorEnum::ConnectionRefused) || has(CONNECTION_REFUSED) {
        let mut m = String::from(tr!("<b>O servidor recusou a conexão.</b>\nA porta pode estar errada ou o serviço desligado."));
        if t.is_ssh() {
            m.push_str(&tr!(
                " O SSH usa a porta 22; se o seu usa outra (ex.: 65002 em algumas hospedagens), \
                 escreva <tt>sftp://{}:PORTA</tt>.",
                esc(&t.ssh_dest())
            ));
        }
        m.push_str(&detail);
        return m;
    }

    if e.matches(gio::IOErrorEnum::TimedOut)
        || e.matches(gio::IOErrorEnum::HostUnreachable)
        || e.matches(gio::IOErrorEnum::NetworkUnreachable)
        || has(UNREACHABLE)
    {
        return format!("{}{detail}", timeout_message(t));
    }

    if e.matches(gio::IOErrorEnum::NotSupported) || has(NOT_SUPPORTED) {
        return match install_hint::command(install_hint::Need::Network) {
            Some(cmd) => tr!(
                "<b>O sistema não tem suporte a <tt>{}://</tt>.</b>\n\
                 Instale os módulos de rede do GIO e abra o Colunas de novo:\n\
                 <tt>{}</tt>{}",
                esc(&t.scheme),
                esc(&cmd),
                detail
            ),
            None => tr!(
                "<b>O sistema não tem suporte a <tt>{}://</tt>.</b>\n\
                 Instale os módulos de rede do GIO (GVfs) pelo gerenciador de pacotes \
                 do sistema e abra o Colunas de novo.{}",
                esc(&t.scheme),
                detail
            ),
        };
    }

    let mut m = tr!("<b>Não foi possível conectar.</b>\n{}", esc(&raw));
    if t.is_ssh() {
        m.push_str(&tr!(
            "\n\nPara ver o motivo exato, teste no terminal: {}\n\
             Se lá funcionar com chave, aqui também funciona (o sistema usa o mesmo \
             <tt>~/.ssh</tt>).",
            ssh_test
        ));
    }
    m
}

/// Passo a passo da chave SSH, já com usuário/servidor/porta do endereço.
fn ssh_key_help(t: &Target) -> String {
    let dest = esc(&t.ssh_dest());
    let pflag = esc(&t.ssh_port_flag());
    let host = esc(if t.host.is_empty() { tr!("servidor") } else { &t.host });
    let user = esc(t.user.as_deref().unwrap_or(tr!("usuario")));
    let port = esc(t.port.as_deref().unwrap_or("22"));
    tr!(
        "<b>Entrar com chave SSH:</b>\n\
         1. Crie uma chave (só uma vez; se já tem <tt>~/.ssh/id_ed25519</tt>, pule):\n\
         \u{2003}<tt>ssh-keygen -t ed25519</tt>\n\
         2. Envie a chave pública para o servidor:\n\
         \u{2003}<tt>ssh-copy-id{0} {1}</tt>\n\
         \u{2003}(ou cole o conteúdo de <tt>~/.ssh/id_ed25519.pub</tt> no painel da \
         hospedagem / em <tt>~/.ssh/authorized_keys</tt> no servidor)\n\
         3. Teste no terminal: <tt>ssh{0} {1}</tt>\n\
         4. Se a chave tem outro nome/lugar, diga qual usar em <tt>~/.ssh/config</tt>:\n\
         <tt>\u{2003}Host meuservidor\n\
         \u{2003}\u{2003}HostName {2}\n\
         \u{2003}\u{2003}Port {3}\n\
         \u{2003}\u{2003}User {4}\n\
         \u{2003}\u{2003}IdentityFile ~/.ssh/minha_chave</tt>\n\
         \u{2003}e conecte com <tt>sftp://meuservidor</tt>\n\
         Se a chave tiver senha, o sistema pede ela na hora (ou rode <tt>ssh-add</tt> antes).",
        pflag,
        dest,
        host,
        port,
        user
    )
}
