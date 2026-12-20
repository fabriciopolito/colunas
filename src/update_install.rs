//! Atualização automática, sempre pelo mesmo caminho da instalação atual
//! (ver `update_env`). Só começa quando o usuário pede, na janela
//! Ajuda → Verificar por atualizações.
//!
//! - Pacote (.deb, .rpm, Arch): baixa o pacote do Release, confere e instala
//!   com o gerenciador do sistema (`apt-get`, `dnf`/`zypper`, `pacman -U`),
//!   que resolve dependências novas. A senha vem pela janela do sistema
//!   (`pkexec`). Como root, o script copia o pacote para uma pasta só dele e
//!   confere o SHA-256 de novo antes de instalar: um pacote trocado depois
//!   da verificação não passa.
//! - Binário do .tar.gz: baixa, confere, extrai só o programa, roda
//!   `--version` para provar que ele abre neste sistema, guarda a versão
//!   atual e troca o arquivo de uma vez (`rename`). Se o novo não abrir
//!   depois da troca, a versão anterior volta. Pasta sem permissão: a troca
//!   (só ela) é feita com `pkexec`.
//! - Código-fonte (`install.sh`): só com o repositório sem alterações e
//!   ligado ao repositório oficial; `git fetch`, avanço só para a frente
//!   (`--ff-only`), `cargo build --release` e a mesma troca do binário. Se a
//!   compilação falhar, o repositório volta para onde estava.
//!
//! Origem e integridade: o `SHA256SUMS` do Release é assinado com minisign
//! e a chave pública vai dentro do Colunas (`update_key.pub`); o
//! comentário assinado precisa ser "colunas <versão>". Nada é trocado antes
//! de tudo conferir.

use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use gtk::{gio, glib};
use sha2::Digest;

use crate::update_env::{Backup, Env, Manager, Method};

pub const INSTALLED: &str = env!("CARGO_PKG_VERSION");

/// Chave pública do minisign (arquivo .pub do `minisign -G`).
const KEY_FILE: &str = include_str!("update_key.pub");

const OFFICIAL_API: &str = "https://api.github.com/repos/fabriciopolito/colunas/releases/latest";
const OFFICIAL_DOWNLOADS: &str = "https://github.com/fabriciopolito/colunas/releases/download/";

/// Maior arquivo aceito do Release (os pacotes têm poucos MB).
const MAX_ASSET: u64 = 300 * 1024 * 1024;
/// SHA256SUMS e a assinatura.
const MAX_SMALL: u64 = 256 * 1024;
/// Quanto da saída dos programas fica guardado para explicar um erro.
const MAX_OUTPUT: usize = 64 * 1024;

/// Um arquivo anexado ao Release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
}

/// Onde consultar e de onde aceitar arquivos. Numa compilação de
/// desenvolvimento (debug), `COLUNAS_UPDATE_TEST_SERVER` troca o servidor
/// para testar com um servidor local; a versão distribuída ignora.
pub struct Server {
    pub api: String,
    pub downloads: String,
    pub allow_http: bool,
}

pub fn server() -> Server {
    #[cfg(debug_assertions)]
    if let Ok(base) = std::env::var("COLUNAS_UPDATE_TEST_SERVER") {
        let base = base.trim_end_matches('/').to_string();
        return Server { api: format!("{base}/latest.json"), downloads: format!("{base}/"), allow_http: true };
    }
    Server { api: OFFICIAL_API.into(), downloads: OFFICIAL_DOWNLOADS.into(), allow_http: false }
}

/// A chave que confere a assinatura. `None` se esta compilação não tiver.
pub fn public_key() -> Option<minisign_verify::PublicKey> {
    #[cfg(debug_assertions)]
    if let Ok(k) = std::env::var("COLUNAS_UPDATE_TEST_KEY") {
        return minisign_verify::PublicKey::from_base64(k.trim()).ok();
    }
    key_from_text(KEY_FILE)
}

fn key_from_text(text: &str) -> Option<minisign_verify::PublicKey> {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with("untrusted comment:"))?;
    minisign_verify::PublicKey::from_base64(line).ok()
}

// ----------------------------------------------------------------------
// Andamento
// ----------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepState {
    Running,
    Done,
}

/// O que a janela mostra enquanto atualiza.
pub trait Report {
    fn step(&self, index: usize, state: StepState);
    fn status(&self, text: &str);
    /// `None`: sem como medir (a barra fica pulsando).
    fn fraction(&self, value: Option<f64>, text: &str);
    fn log(&self, line: &str);
    /// Cancelar só enquanto nada foi trocado.
    fn cancellable(&self, on: bool);
}

/// O `Report` é compartilhado com os temporizadores do andamento.
pub type R = Rc<dyn Report>;

/// Etapas mostradas na janela, conforme o método.
pub fn step_names(method: &Method) -> Vec<&'static str> {
    match method {
        Method::Source { .. } => vec![tr!("Atualizar o código"), tr!("Compilar"), tr!("Instalar")],
        _ => vec![tr!("Baixar"), tr!("Verificar"), tr!("Instalar")],
    }
}

pub fn restore_step_names() -> Vec<&'static str> {
    vec![tr!("Conferir a cópia guardada"), tr!("Restaurar")]
}

/// Como ficou a instalação depois de uma falha.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum After {
    /// Nada foi alterado.
    Untouched,
    /// A troca chegou a acontecer, mas a versão anterior voltou.
    Restored,
    /// O gerenciador de pacotes falhou no meio: o estado é o que ele deixou.
    PackageManager,
    /// Não foi possível pôr a versão anterior de volta.
    Broken,
}

#[derive(Debug)]
pub struct Failure {
    pub cause: String,
    pub after: After,
}

impl Failure {
    fn new(cause: impl Into<String>) -> Self {
        Failure { cause: cause.into(), after: After::Untouched }
    }
    fn with(cause: impl Into<String>, after: After) -> Self {
        Failure { cause: cause.into(), after }
    }
    fn cancelled() -> Self {
        Failure::new(tr!("A atualização foi cancelada."))
    }
}

/// Atualização concluída.
pub struct Installed {
    pub version: String,
}

// ----------------------------------------------------------------------
// Programas externos
// ----------------------------------------------------------------------

struct Run {
    /// Código de saída; `None` se foi interrompido por sinal.
    code: Option<i32>,
    output: String,
}

impl Run {
    fn ok(&self) -> bool {
        self.code == Some(0)
    }
    fn last_lines(&self, n: usize) -> String {
        let lines: Vec<&str> = self.output.lines().filter(|l| !l.trim().is_empty()).collect();
        lines[lines.len().saturating_sub(n)..].join("\n")
    }
}

enum RunError {
    Spawn(String),
    Cancelled,
}

impl From<RunError> for Failure {
    fn from(e: RunError) -> Self {
        match e {
            RunError::Spawn(msg) => Failure::new(msg),
            RunError::Cancelled => Failure::cancelled(),
        }
    }
}

#[derive(Default)]
struct Opts<'a> {
    cwd: Option<&'a Path>,
    env: Vec<(&'a str, OsString)>,
    unset: Vec<&'a str>,
    /// Não mostrar a linha de comando no log (comandos internos).
    quiet: bool,
    /// Não mostrar a saída no log.
    silent: bool,
}

/// Roda um programa, passando a saída (com a de erro) para o log, linha a
/// linha. Cancelar mata o programa.
async fn run(argv: &[&OsStr], opts: Opts<'_>, r: &R, c: Option<&gio::Cancellable>) -> Result<Run, RunError> {
    if c.map(|c| c.is_cancelled()).unwrap_or(false) {
        return Err(RunError::Cancelled);
    }
    if !opts.quiet {
        let shown: Vec<String> = argv.iter().map(|a| a.to_string_lossy().into_owned()).collect();
        // O script do pkexec é longo: mostra só o começo.
        let shown: Vec<String> = shown.into_iter().map(|a| if a.contains('\n') { "…".into() } else { a }).collect();
        r.log(&format!("$ {}", shown.join(" ")));
    }
    let launcher = gio::SubprocessLauncher::new(gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_MERGE);
    if let Some(dir) = opts.cwd {
        launcher.set_cwd(dir);
    }
    for (k, v) in &opts.env {
        launcher.setenv(k, v, true);
    }
    for k in &opts.unset {
        launcher.unsetenv(k);
    }
    let process = launcher.spawn(argv).map_err(|e| RunError::Spawn(e.message().to_string()))?;
    let handler = c.and_then(|c| {
        let p = process.clone();
        c.connect_cancelled_local(move |_| p.force_exit())
    });
    let mut output = String::new();
    if let Some(pipe) = process.stdout_pipe() {
        let mut pending: Vec<u8> = Vec::new();
        loop {
            match pipe.read_future(vec![0u8; 8192], glib::Priority::DEFAULT).await {
                Ok((buf, n)) if n > 0 => {
                    pending.extend_from_slice(&buf[..n]);
                    while let Some(pos) = pending.iter().position(|&b| b == b'\n' || b == b'\r') {
                        let line: Vec<u8> = pending.drain(..=pos).collect();
                        let line = String::from_utf8_lossy(&line[..line.len() - 1]).into_owned();
                        if !line.trim().is_empty() {
                            if !opts.silent {
                                r.log(&line);
                            }
                            push_capped(&mut output, &line);
                        }
                    }
                }
                _ => break,
            }
        }
        if !pending.is_empty() {
            let line = String::from_utf8_lossy(&pending).into_owned();
            if !opts.silent {
                r.log(&line);
            }
            push_capped(&mut output, &line);
        }
    }
    let _ = process.wait_future().await;
    if let (Some(c), Some(h)) = (c, handler) {
        c.disconnect_cancelled(h);
    }
    if c.map(|c| c.is_cancelled()).unwrap_or(false) {
        return Err(RunError::Cancelled);
    }
    let code = process.has_exited().then(|| process.exit_status());
    Ok(Run { code, output })
}

fn push_capped(output: &mut String, line: &str) {
    output.push_str(line);
    output.push('\n');
    if output.len() > MAX_OUTPUT {
        let mut cut = output.len() - MAX_OUTPUT;
        while !output.is_char_boundary(cut) {
            cut += 1;
        }
        output.drain(..cut);
    }
}

fn os(s: &str) -> &OsStr {
    OsStr::new(s)
}

// ----------------------------------------------------------------------
// Atualizar
// ----------------------------------------------------------------------

/// Atualiza para `version` (sem o "v"), pelo método de `env`.
pub async fn update(env: &Env, version: &str, assets: &[Asset], r: &R, c: &gio::Cancellable) -> Result<Installed, Failure> {
    let method = env.method.clone().ok_or_else(|| Failure::new(tr!("Não foi possível identificar como o Colunas foi instalado.")))?;
    let result = match &method {
        Method::Source { repo } => update_source(env, repo, version, r, c).await,
        _ => update_from_release(env, &method, version, assets, r, c).await,
    };
    // A pasta de trabalho não guarda nada que valha a pena depois.
    let _ = std::fs::remove_dir_all(work_dir());
    result
}

async fn update_from_release(
    env: &Env,
    method: &Method,
    version: &str,
    assets: &[Asset],
    r: &R,
    c: &gio::Cancellable,
) -> Result<Installed, Failure> {
    let srv = server();
    let key = public_key().ok_or_else(|| Failure::new(tr!("Esta compilação do Colunas não tem a chave para conferir a assinatura das atualizações.")))?;

    // 1. Baixar
    r.step(0, StepState::Running);
    r.cancellable(true);
    let picked = pick_assets(method, version, assets, &srv.downloads).map_err(|missing| {
        Failure::new(tr!("O Release {} não traz o arquivo esperado para esta instalação: {}", version, missing))
    })?;
    let work = prepare_work_dir().map_err(|e| Failure::new(tr!("Não foi possível criar a pasta temporária da atualização: {}", e)))?;
    let need = picked.asset.size.saturating_mul(3) + 50 * 1024 * 1024;
    if let Some(free) = free_space(&work) {
        if free < need {
            return Err(Failure::new(tr!(
                "Falta espaço em disco: são precisos {} livres em “{}” e há {}.",
                crate::util::format_size(need),
                work.display(),
                crate::util::format_size(free)
            )));
        }
    }
    let sums_path = work.join("SHA256SUMS");
    let sig_path = work.join("SHA256SUMS.minisig");
    let file = work.join(&picked.asset.name);
    r.status(&tr!("Baixando a versão {}…", version));
    download(&picked.sig.url, &sig_path, Some(picked.sig.size), &srv, r, c).await?;
    download(&picked.sums.url, &sums_path, Some(picked.sums.size), &srv, r, c).await?;
    download(&picked.asset.url, &file, Some(picked.asset.size), &srv, r, c).await?;
    r.step(0, StepState::Done);

    // 2. Verificar
    r.step(1, StepState::Running);
    r.status(tr!("Conferindo a assinatura e a integridade dos arquivos…"));
    r.fraction(None, "");
    let sums = read_small(&sums_path)?;
    let sig = read_small(&sig_path)?;
    verify_signature(&key, &sums, &String::from_utf8_lossy(&sig), version).map_err(Failure::new)?;
    r.log(tr!("Assinatura do SHA256SUMS conferida."));
    let sums = String::from_utf8_lossy(&sums).into_owned();
    let expected = find_sum(&sums, &picked.asset.name)
        .ok_or_else(|| Failure::new(tr!("O arquivo “{}” não está na lista assinada do Release.", picked.asset.name)))?;
    let actual = sha256_file_async(&file).await?;
    if actual != expected {
        return Err(Failure::new(tr!("O arquivo baixado está diferente do publicado (SHA-256 não confere). Pode ter sido corrompido no caminho.")));
    }
    r.log(&format!("SHA-256 {}  {}", actual, picked.asset.name));
    if std::fs::metadata(&file).map(|m| m.len()).unwrap_or(0) != picked.asset.size {
        return Err(Failure::new(tr!("O tamanho do arquivo baixado não confere com o publicado.")));
    }

    match method {
        Method::Package(m) => {
            check_package_file(*m, &file, version, r, c).await?;
            r.step(1, StepState::Done);
            // 3. Instalar
            r.step(2, StepState::Running);
            r.cancellable(false);
            r.fraction(None, "");
            r.status(&tr!("Instalando com o {}… O sistema vai pedir a senha de administrador.", manager_name(*m)));
            install_package(*m, &file, &actual, r).await?;
            let now = installed_package_version(*m, r).await;
            if now.as_deref().and_then(|v| crate::update_check::compare_versions(v, version)) != Some(std::cmp::Ordering::Equal) {
                return Err(Failure::with(
                    tr!("O gerenciador de pacotes terminou, mas a versão registrada é “{}”, não {}.", now.unwrap_or_default(), version),
                    After::PackageManager,
                ));
            }
        }
        _ => {
            r.status(tr!("Conferindo se a nova versão abre neste sistema…"));
            let new_bin = work.join("colunas.novo");
            let (archive, dest, v) = (file.clone(), new_bin.clone(), version.to_string());
            gio::spawn_blocking(move || extract_binary(&archive, &v, &dest))
                .await
                .map_err(|_| Failure::new(tr!("Erro inesperado ao extrair o arquivo.")))?
                .map_err(Failure::new)?;
            check_runs(&new_bin, version, true, env).await?;
            r.step(1, StepState::Done);
            // 3. Instalar
            r.step(2, StepState::Running);
            install_binary(env, &new_bin, version, r).await?;
        }
    }
    r.step(2, StepState::Done);
    Ok(Installed { version: version.to_string() })
}

/// Os três arquivos do Release usados por um método.
#[derive(Debug, PartialEq, Eq)]
pub struct Picked {
    pub asset: Asset,
    pub sums: Asset,
    pub sig: Asset,
}

/// Escolhe o arquivo do Release para o método. O erro diz o que faltou.
pub fn pick_assets(method: &Method, version: &str, assets: &[Asset], prefix: &str) -> Result<Picked, String> {
    let wanted: Box<dyn Fn(&str) -> bool> = match method {
        Method::Package(Manager::Apt) => {
            let name = format!("colunas_{version}_amd64.deb");
            Box::new(move |n| n == name)
        }
        Method::Package(Manager::Dnf | Manager::Zypper) => {
            let start = format!("colunas-{version}-");
            Box::new(move |n| n.starts_with(&start) && n.ends_with(".x86_64.rpm"))
        }
        Method::Package(Manager::Pacman) => {
            let start = format!("colunas-{version}-");
            Box::new(move |n| n.starts_with(&start) && n.ends_with("-x86_64.pkg.tar.zst"))
        }
        Method::Binary => {
            let name = format!("colunas-{version}-linux-x86_64.tar.gz");
            Box::new(move |n| n == name)
        }
        Method::Source { .. } => return Err("—".into()),
    };
    // Só arquivos do próprio Release, com nome simples e tamanho razoável.
    let valid = |a: &&Asset| {
        a.url.starts_with(prefix)
            && !a.name.contains('/')
            && !a.name.starts_with('.')
            && a.size > 0
            && a.size <= MAX_ASSET
    };
    let find = |pred: &dyn Fn(&str) -> bool| assets.iter().filter(valid).find(|a| pred(&a.name)).cloned();
    let asset = find(&*wanted).ok_or_else(|| match method {
        Method::Package(Manager::Apt) => format!("colunas_{version}_amd64.deb"),
        Method::Package(Manager::Pacman) => format!("colunas-{version}-*-x86_64.pkg.tar.zst"),
        Method::Package(_) => format!("colunas-{version}-*.x86_64.rpm"),
        _ => format!("colunas-{version}-linux-x86_64.tar.gz"),
    })?;
    let sums = find(&|n| n == "SHA256SUMS").filter(|a| a.size <= MAX_SMALL).ok_or("SHA256SUMS")?;
    let sig = find(&|n| n == "SHA256SUMS.minisig").filter(|a| a.size <= MAX_SMALL).ok_or("SHA256SUMS.minisig")?;
    Ok(Picked { asset, sums, sig })
}

/// Confere a assinatura do SHA256SUMS e que ela é desta versão.
pub fn verify_signature(key: &minisign_verify::PublicKey, sums: &[u8], sig: &str, version: &str) -> Result<(), String> {
    let signature = minisign_verify::Signature::decode(sig)
        .map_err(|_| tr!("A assinatura do Release está num formato inválido.").to_string())?;
    key.verify(sums, &signature, false)
        .map_err(|_| tr!("A assinatura do Release não confere com a chave do Colunas. A atualização foi recusada por segurança.").to_string())?;
    if signature.trusted_comment().trim() != format!("colunas {version}") {
        return Err(tr!("A assinatura é válida, mas não é da versão {}. A atualização foi recusada por segurança.", version));
    }
    Ok(())
}

/// SHA-256 de um arquivo na lista (`<hash>  <nome>` ou `<hash> *<nome>`).
pub fn find_sum(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let (hash, rest) = line.trim().split_once(char::is_whitespace)?;
        let file = rest.trim_start().trim_start_matches('*');
        (file == name && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())).then(|| hash.to_ascii_lowercase())
    })
}

fn read_small(path: &Path) -> Result<Vec<u8>, Failure> {
    let mut data = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(MAX_SMALL + 1).read_to_end(&mut data))
        .map_err(|e| Failure::new(tr!("Não foi possível ler “{}”: {}", path.display(), e)))?;
    if data.len() as u64 > MAX_SMALL {
        return Err(Failure::new(tr!("“{}” é grande demais.", path.display())));
    }
    Ok(data)
}

pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = sha2::Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

async fn sha256_file_async(path: &Path) -> Result<String, Failure> {
    let p = path.to_path_buf();
    gio::spawn_blocking(move || sha256_file(&p))
        .await
        .map_err(|_| Failure::new(tr!("Erro inesperado ao conferir o arquivo.")))?
        .map_err(|e| Failure::new(tr!("Não foi possível ler “{}”: {}", path.display(), e)))
}

fn work_dir() -> PathBuf {
    glib::user_cache_dir().join("colunas").join("atualizacao")
}

/// Pasta de trabalho nova e vazia, só deste usuário.
fn prepare_work_dir() -> std::io::Result<PathBuf> {
    let dir = work_dir();
    match std::fs::remove_dir_all(&dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir.parent().unwrap_or(&dir))?;
    std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
    Ok(dir)
}

pub fn free_space(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: caminho terminado em zero e struct do tamanho certo.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    Some(st.f_bavail as u64 * st.f_frsize as u64)
}

/// Baixa com o curl (ou o wget), mostrando o andamento pelo tamanho do
/// arquivo. Só HTTPS, também nos redirecionamentos.
async fn download(url: &str, dest: &Path, size: Option<u64>, srv: &Server, r: &R, c: &gio::Cancellable) -> Result<(), Failure> {
    let ua = format!("Colunas/{INSTALLED}");
    let dest_s = dest.as_os_str();
    let mut curl: Vec<&OsStr> = [
        "curl", "--fail", "--location", "--silent", "--show-error",
        "--connect-timeout", "20", "--speed-limit", "1024", "--speed-time", "60",
        "--user-agent", &ua,
    ]
    .iter()
    .map(|s| os(s))
    .collect();
    if !srv.allow_http {
        curl.extend([os("--proto"), os("=https"), os("--proto-redir"), os("=https")]);
    }
    curl.extend([os("--output"), dest_s, os(url)]);
    let ua_arg = format!("--user-agent={ua}");
    let mut out_arg = OsString::from("--output-document=");
    out_arg.push(dest_s);
    let mut wget: Vec<&OsStr> = ["wget", "--quiet", "--tries=3", "--timeout=30", &ua_arg].iter().map(|s| os(s)).collect();
    if !srv.allow_http {
        wget.push(os("--https-only"));
    }
    wget.extend([out_arg.as_os_str(), os(url)]);

    let name = dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    // O andamento é lido do tamanho do arquivo enquanto ele cresce.
    let tick = {
        let (r, path, name, total) = (r.clone(), dest.to_path_buf(), name.clone(), size.unwrap_or(0));
        move || {
            if total > MAX_SMALL {
                let got = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0).min(total);
                let text = format!("{} — {} / {}", name, crate::util::format_size(got), crate::util::format_size(total));
                r.fraction(Some(got as f64 / total as f64), &text);
            }
        }
    };
    let tick = Rc::new(tick);
    let source = {
        let tick = tick.clone();
        glib::timeout_add_local(Duration::from_millis(200), move || {
            tick();
            glib::ControlFlow::Continue
        })
    };

    let mut last: Option<Failure> = None;
    for argv in [curl, wget] {
        if crate::update_env::find_program(&argv[0].to_string_lossy()).is_none() {
            continue;
        }
        let _ = std::fs::remove_file(dest);
        let result = match run(&argv, Opts::default(), r, Some(c)).await {
            Ok(result) => result,
            Err(e) => {
                source.remove();
                let _ = std::fs::remove_file(dest);
                return Err(e.into());
            }
        };
        if result.ok() {
            tick();
            last = None;
            break;
        }
        last = Some(Failure::new(download_error(argv[0] == os("curl"), &result)));
        // O wget só entra se o curl não existir: um erro de rede no curl
        // seria o mesmo no wget.
        break;
    }
    source.remove();
    if let Some(f) = last {
        let _ = std::fs::remove_file(dest);
        return Err(f);
    }
    if !dest.is_file() {
        return Err(Failure::new(tr!("Para atualizar é preciso ter o curl ou o wget instalado.")));
    }
    if let Some(total) = size {
        if std::fs::metadata(dest).map(|m| m.len()).unwrap_or(0) != total {
            return Err(Failure::new(tr!("O download de “{}” terminou incompleto.", name)));
        }
    }
    Ok(())
}

fn download_error(curl: bool, run: &Run) -> String {
    let out = run.output.to_lowercase();
    let code = run.code.unwrap_or(-1);
    let cause = if out.contains("no space left") || (curl && code == 23) {
        tr!("Falta espaço em disco para baixar a atualização.")
    } else if (curl && matches!(code, 6 | 7)) || (!curl && code == 4) || out.contains("could not resolve") || out.contains("failed to connect") {
        tr!("Sem conexão com o servidor de atualizações. Confira a conexão com a internet.")
    } else if (curl && code == 28) || out.contains("timed out") {
        tr!("A conexão ficou lenta demais ou caiu durante o download.")
    } else if (curl && code == 22) || (!curl && code == 8) {
        tr!("O servidor recusou o download do arquivo (ele pode ter sido removido do Release).")
    } else if (curl && matches!(code, 35 | 51 | 60)) || (!curl && code == 5) {
        tr!("Não foi possível confirmar a identidade do servidor (certificado HTTPS). A atualização foi recusada por segurança.")
    } else {
        tr!("O download falhou.")
    };
    let detail = run.last_lines(3);
    if detail.is_empty() {
        cause.to_string()
    } else {
        format!("{cause}\n{detail}")
    }
}

// ----------------------------------------------------------------------
// Pacotes
// ----------------------------------------------------------------------

pub fn manager_name(m: Manager) -> &'static str {
    match m {
        Manager::Apt => "apt",
        Manager::Dnf => "dnf",
        Manager::Zypper => "zypper",
        Manager::Pacman => "pacman",
    }
}

/// Confere nome e versão gravados dentro do pacote.
async fn check_package_file(m: Manager, file: &Path, version: &str, r: &R, c: &gio::Cancellable) -> Result<(), Failure> {
    let f = file.as_os_str();
    let argv: Vec<&OsStr> = match m {
        Manager::Apt => vec![os("dpkg-deb"), os("-f"), f, os("Package"), os("Version")],
        Manager::Dnf | Manager::Zypper => {
            vec![os("rpm"), os("-qp"), os("--nosignature"), os("--queryformat"), os("Package: %{NAME}\nVersion: %{VERSION}\n"), f]
        }
        Manager::Pacman => vec![os("pacman"), os("-Qip"), f],
    };
    let out = run(&argv, Opts { env: vec![("LC_ALL", "C".into())], ..Default::default() }, r, Some(c)).await?;
    let (name, found) = package_fields(&out.output);
    if !out.ok() || name.as_deref() != Some("colunas") {
        return Err(Failure::new(tr!("O pacote baixado não é um pacote do Colunas.")));
    }
    if found.as_deref().and_then(|v| crate::update_check::compare_versions(v, version)) != Some(std::cmp::Ordering::Equal) {
        return Err(Failure::new(tr!("O pacote baixado é da versão “{}”, não da {}.", found.unwrap_or_default(), version)));
    }
    Ok(())
}

/// Nome e versão na saída do dpkg-deb, rpm ou pacman ("Campo : valor").
pub fn package_fields(out: &str) -> (Option<String>, Option<String>) {
    let field = |keys: &[&str]| {
        out.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            keys.contains(&k.trim()).then(|| v.trim().to_string()).filter(|v| !v.is_empty())
        })
    };
    (field(&["Package", "Name"]), field(&["Version"]))
}

/// Script que o root roda (`pkexec /bin/sh -c SCRIPT`). Argumentos: o
/// pacote, o SHA-256 conferido, o gerenciador e a extensão.
const SCRIPT_PACKAGE: &str = r#"set -u
src=$1; sum=$2; mgr=$3; ext=$4
case "$ext" in .deb|.rpm|.pkg.tar.zst) ;; *) exit 95 ;; esac
d=$(mktemp -d /tmp/colunas-atualizacao.XXXXXX) || exit 90
trap 'rm -rf "$d"' EXIT
f="$d/colunas$ext"
cp -- "$src" "$f" || exit 90
chmod 755 "$d"; chmod 644 "$f"
printf '%s  %s\n' "$sum" "$f" | sha256sum -c --status - || exit 91
case "$mgr" in
  apt) DEBIAN_FRONTEND=noninteractive apt-get install -y -o DPkg::Lock::Timeout=120 -o Dpkg::Options::=--force-confold "$f" ;;
  dnf) dnf install -y "$f" ;;
  zypper) zypper --non-interactive install --allow-unsigned-rpm "$f" ;;
  pacman) pacman -U --noconfirm "$f" ;;
  *) exit 95 ;;
esac
rc=$?
exit "$rc"
"#;

fn package_ext(m: Manager) -> &'static str {
    match m {
        Manager::Apt => ".deb",
        Manager::Dnf | Manager::Zypper => ".rpm",
        Manager::Pacman => ".pkg.tar.zst",
    }
}

async fn install_package(m: Manager, file: &Path, sha: &str, r: &R) -> Result<(), Failure> {
    let argv: Vec<&OsStr> = vec![
        os("pkexec"), os("/bin/sh"), os("-c"), os(SCRIPT_PACKAGE), os("colunas-atualizar"),
        file.as_os_str(), os(sha), os(manager_name(m)), os(package_ext(m)),
    ];
    let out = run(&argv, Opts::default(), r, None).await?;
    if out.ok() {
        return Ok(());
    }
    Err(match pkexec_failure(&out) {
        Some(f) => f,
        None => {
            let cause = match out.code {
                Some(90) => tr!("Não foi possível preparar o pacote na pasta temporária do sistema.").to_string(),
                Some(91) => tr!("O pacote mudou depois de conferido; a instalação foi interrompida por segurança.").to_string(),
                _ => package_error(m, &out),
            };
            let after = if matches!(out.code, Some(90 | 91 | 95)) { After::Untouched } else { After::PackageManager };
            Failure::with(cause, after)
        }
    })
}

/// Senha recusada ou janela fechada (códigos do pkexec).
fn pkexec_failure(out: &Run) -> Option<Failure> {
    let lower = out.output.to_lowercase();
    match out.code {
        Some(126) => Some(Failure::new(tr!("A senha de administrador não foi informada; nada foi instalado."))),
        Some(127) if lower.contains("authentication agent") || lower.contains("agente de autentica") => {
            Some(Failure::new(tr!("Não há um agente de autenticação rodando para pedir a senha de administrador.")))
        }
        Some(127) => Some(Failure::new(tr!("O administrador não autorizou (senha errada ou sem permissão para usar o pkexec)."))),
        _ => None,
    }
}

/// Explica o erro do gerenciador de pacotes pelo que ele escreveu.
fn package_error(m: Manager, out: &Run) -> String {
    let lower = out.output.to_lowercase();
    let cause = if lower.contains("could not get lock") || lower.contains("unable to lock database") || lower.contains("system management is locked") || lower.contains("waiting for process") && m == Manager::Dnf || (m == Manager::Zypper && out.code == Some(7)) {
        tr!("Outro programa está instalando ou atualizando pacotes. Espere ele terminar e tente de novo.")
    } else if lower.contains("no space left") || lower.contains("not enough free space") || lower.contains("insufficient space") || lower.contains("disk space") {
        tr!("Falta espaço em disco para instalar o pacote.")
    } else if lower.contains("unmet dependencies") || lower.contains("unable to satisfy") || lower.contains("nothing provides") || lower.contains("could not satisfy") || lower.contains("target not found") || lower.contains("broken packages") {
        tr!("O gerenciador de pacotes não encontrou uma dependência da nova versão. A lista de pacotes do sistema pode estar desatualizada.")
    } else if lower.contains("temporary failure resolving") || lower.contains("failed to retrieve") || lower.contains("could not resolve") || lower.contains("failed retrieving") {
        tr!("O gerenciador de pacotes não conseguiu baixar as dependências (sem conexão com os repositórios do sistema).")
    } else if lower.contains("conflict") {
        tr!("O gerenciador de pacotes encontrou um conflito com outro pacote instalado.")
    } else {
        tr!("O gerenciador de pacotes informou um erro.")
    };
    let detail = out.last_lines(4);
    let code = out.code.map(|c| c.to_string()).unwrap_or_else(|| "—".into());
    format!("{} ({} {})\n{}", cause, manager_name(m), tr!("código {}", code), detail)
}

async fn installed_package_version(m: Manager, r: &R) -> Option<String> {
    let argv: Vec<&OsStr> = match m {
        Manager::Apt => vec![os("dpkg-query"), os("-W"), os("-f=${Version}"), os("colunas")],
        Manager::Dnf | Manager::Zypper => vec![os("rpm"), os("-q"), os("--queryformat"), os("%{VERSION}"), os("colunas")],
        Manager::Pacman => vec![os("pacman"), os("-Q"), os("colunas")],
    };
    let out = run(&argv, Opts { env: vec![("LC_ALL", "C".into())], ..Default::default() }, r, None).await.ok()?;
    if !out.ok() {
        return None;
    }
    let text = out.output.trim();
    Some(text.strip_prefix("colunas ").unwrap_or(text).trim().to_string())
}

// ----------------------------------------------------------------------
// Binário (.tar.gz e código-fonte)
// ----------------------------------------------------------------------

/// Extrai só `colunas-<versão>-linux-x86_64/colunas` para `dest`.
pub fn extract_binary(archive: &Path, version: &str, dest: &Path) -> Result<(), String> {
    let wanted = PathBuf::from(format!("colunas-{version}-linux-x86_64/colunas"));
    let file = std::fs::File::open(archive).map_err(|e| e.to_string())?;
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(file));
    let entries = tar.entries().map_err(|e| tr!("O arquivo .tar.gz está danificado: {}", e))?;
    for entry in entries {
        let mut entry = entry.map_err(|e| tr!("O arquivo .tar.gz está danificado: {}", e))?;
        let path = entry.path().map_err(|e| e.to_string())?.into_owned();
        if path != wanted {
            continue;
        }
        // Arquivo comum (ou "sparse", com buracos, que o tar remonta ao ler).
        let kind = entry.header().entry_type();
        if !(kind.is_file() || kind.is_gnu_sparse()) || entry.size() > MAX_ASSET {
            return Err(tr!("O programa dentro do .tar.gz não é um arquivo comum.").to_string());
        }
        let _ = std::fs::remove_file(dest);
        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o700)
            .open(dest)
            .map_err(|e| e.to_string())?;
        std::io::copy(&mut entry, &mut out).map_err(|e| e.to_string())?;
        out.sync_all().map_err(|e| e.to_string())?;
        std::fs::set_permissions(dest, std::fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
        return Ok(());
    }
    Err(tr!("O programa não foi encontrado dentro do .tar.gz.").to_string())
}

/// Roda `<bin> --version` e confere a versão. `exact`: igual a `version`;
/// senão, pelo menos `version` (código-fonte pode estar à frente da tag).
async fn check_runs(bin: &Path, version: &str, exact: bool, env: &Env) -> Result<String, Failure> {
    let b = bin.to_path_buf();
    let result = gio::spawn_blocking(move || version_of(&b))
        .await
        .map_err(|_| Failure::new(tr!("Erro inesperado ao testar a nova versão.")))?;
    let out = match result {
        Ok(out) => out,
        Err(err) => {
            let cause = if err.contains("GLIBC_") {
                tr!("A nova versão precisa de uma glibc mais nova que a deste sistema ({}).", env.glibc.clone().unwrap_or_else(|| "?".into()))
            } else {
                tr!("A nova versão não abriu neste sistema.").to_string()
            };
            return Err(Failure::new(format!("{cause}\n{}", err.trim())));
        }
    };
    let found = out.trim().strip_prefix("Colunas ").unwrap_or("").trim().to_string();
    let ord = crate::update_check::compare_versions(&found, version);
    let ok = if exact { ord == Some(std::cmp::Ordering::Equal) } else { matches!(ord, Some(std::cmp::Ordering::Equal | std::cmp::Ordering::Greater)) };
    if !ok {
        return Err(Failure::new(tr!("A nova versão se identificou como “{}”, não como {}.", out.trim(), version)));
    }
    Ok(found)
}

/// `--version` com tempo máximo de 15 s.
fn version_of(bin: &Path) -> Result<String, String> {
    let mut child = std::process::Command::new(bin)
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let start = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() > Duration::from_secs(15) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(tr!("A nova versão não respondeu.").to_string());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(e.to_string()),
        }
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).into_owned())
    }
}

/// Guarda a versão atual, troca o arquivo e confere a nova. Se ela não
/// abrir, põe a anterior de volta.
async fn install_binary(env: &Env, new_bin: &Path, version: &str, r: &R) -> Result<(), Failure> {
    r.cancellable(false);
    r.fraction(None, "");
    r.status(tr!("Guardando uma cópia da versão atual…"));
    let (exe, dir) = (env.exe.clone(), crate::update_env::backup_dir());
    let backup = gio::spawn_blocking(move || save_backup(&exe, &dir))
        .await
        .map_err(|_| Failure::new(tr!("Erro inesperado ao guardar a versão atual.")))?
        .map_err(|e| Failure::new(tr!("Não foi possível guardar uma cópia da versão atual: {}", e)))?;
    r.log(&tr!("Cópia da versão {} guardada em “{}”.", INSTALLED, backup.file.display()));

    r.status(if env.writable { tr!("Trocando o programa…") } else { tr!("Trocando o programa… O sistema vai pedir a senha de administrador.") });
    let sha = sha256_file_async(new_bin).await?;
    replace(env, new_bin, &sha, r).await?;
    r.log(&tr!("Programa trocado: “{}”.", env.exe.display()));

    r.status(tr!("Conferindo a versão instalada…"));
    if let Err(fail) = check_runs(&env.exe, version, false, env).await {
        r.log(&fail.cause);
        r.status(tr!("A nova versão não abriu; restaurando a anterior…"));
        let after = match replace(env, &backup.file, &backup.sha256, r).await {
            Ok(()) => After::Restored,
            Err(_) => After::Broken,
        };
        return Err(Failure::with(fail.cause, after));
    }
    Ok(())
}

/// Copia `exe` para a pasta das cópias e anota de onde veio.
fn save_backup(exe: &Path, dir: &Path) -> std::io::Result<Backup> {
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let tmp = dir.join("colunas.tmp");
    let file = dir.join("colunas");
    let _ = std::fs::remove_file(&tmp);
    {
        let mut src = std::fs::File::open(exe)?;
        let mut out = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o700).open(&tmp)?;
        std::io::copy(&mut src, &mut out)?;
        out.sync_all()?;
    }
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    std::fs::rename(&tmp, &file)?;
    let sha256 = sha256_file(&file)?;
    let info = format!("path={}\nversion={}\nsha256={}\n", exe.display(), INSTALLED, sha256);
    let info_tmp = dir.join("info.tmp");
    std::fs::write(&info_tmp, info)?;
    std::fs::rename(&info_tmp, dir.join("info"))?;
    Ok(Backup { file, version: INSTALLED.to_string(), sha256 })
}

/// Script do root para trocar o binário numa pasta sem permissão de escrita.
/// Argumentos: arquivo novo, SHA-256 dele e o destino.
const SCRIPT_BINARY: &str = r#"set -u
new=$1; sum=$2; dst=$3
[ -f "$dst" ] && [ ! -L "$dst" ] || exit 92
dir=$(dirname -- "$dst")
t=$(mktemp "$dir/.colunas-atualizacao.XXXXXX") || exit 93
if ! cat -- "$new" > "$t"; then rm -f -- "$t"; exit 93; fi
if ! printf '%s  %s\n' "$sum" "$t" | sha256sum -c --status -; then rm -f -- "$t"; exit 91; fi
chown --reference="$dst" -- "$t" 2>/dev/null
chmod --reference="$dst" -- "$t" 2>/dev/null || chmod 755 -- "$t"
if ! mv -f -- "$t" "$dst"; then rm -f -- "$t"; exit 94; fi
sync
exit 0
"#;

/// Põe `src` no lugar do programa, de uma vez.
async fn replace(env: &Env, src: &Path, sha: &str, r: &R) -> Result<(), Failure> {
    if env.writable {
        let (src, dst) = (src.to_path_buf(), env.exe.clone());
        return gio::spawn_blocking(move || replace_file(&src, &dst))
            .await
            .map_err(|_| Failure::new(tr!("Erro inesperado ao trocar o programa.")))?
            .map_err(|e| Failure::new(replace_error(&e)));
    }
    let argv: Vec<&OsStr> = vec![
        os("pkexec"), os("/bin/sh"), os("-c"), os(SCRIPT_BINARY), os("colunas-atualizar"),
        src.as_os_str(), os(sha), env.exe.as_os_str(),
    ];
    let out = run(&argv, Opts::default(), r, None).await?;
    if out.ok() {
        return Ok(());
    }
    if let Some(f) = pkexec_failure(&out) {
        return Err(f);
    }
    let cause = match out.code {
        Some(91) => tr!("O arquivo mudou depois de conferido; a troca foi interrompida por segurança.").to_string(),
        Some(92) => tr!("O programa instalado não é um arquivo comum; a troca foi recusada.").to_string(),
        Some(93) if out.output.to_lowercase().contains("no space") => tr!("Falta espaço em disco na pasta do programa.").to_string(),
        _ => format!("{}\n{}", tr!("Não foi possível trocar o programa."), out.last_lines(3)),
    };
    Err(Failure::new(cause))
}

/// Grava o novo ao lado do atual (mesmo disco) e troca com `rename`: quem
/// abrir o programa vê o arquivo inteiro, o velho ou o novo. O processo em
/// execução continua com o arquivo antigo até fechar.
pub fn replace_file(src: &Path, dst: &Path) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(dst)?;
    if !meta.file_type().is_file() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a regular file"));
    }
    let dir = dst.parent().ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "no parent"))?;
    let size = std::fs::metadata(src)?.len();
    if let Some(free) = free_space(dir) {
        if free < size + 1024 * 1024 {
            return Err(std::io::Error::from_raw_os_error(libc::ENOSPC));
        }
    }
    let tmp = dir.join(format!(".colunas-atualizacao-{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let result = (|| {
        let mut input = std::fs::File::open(src)?;
        let mut out = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o700).open(&tmp)?;
        std::io::copy(&mut input, &mut out)?;
        out.flush()?;
        out.sync_all()?;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(meta.permissions().mode() & 0o7777 | 0o500))?;
        std::fs::rename(&tmp, dst)?;
        if let Ok(d) = std::fs::File::open(dir) {
            let _ = d.sync_all();
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn replace_error(e: &std::io::Error) -> String {
    match e.raw_os_error() {
        Some(libc::ENOSPC) => tr!("Falta espaço em disco na pasta do programa.").to_string(),
        Some(libc::EACCES | libc::EPERM | libc::EROFS) => tr!("Sem permissão para trocar o programa na pasta dele.").to_string(),
        Some(libc::ETXTBSY) => tr!("O arquivo do programa está em uso e não pôde ser trocado.").to_string(),
        _ => tr!("Não foi possível trocar o programa: {}", e),
    }
}

/// Põe de volta a cópia guardada da versão anterior.
pub async fn restore(env: &Env, backup: &Backup, r: &R) -> Result<Installed, Failure> {
    r.step(0, StepState::Running);
    r.cancellable(false);
    r.fraction(None, "");
    r.status(tr!("Conferindo a cópia guardada…"));
    if sha256_file_async(&backup.file).await? != backup.sha256 {
        return Err(Failure::new(tr!("A cópia guardada da versão anterior está danificada; nada foi alterado.")));
    }
    r.step(0, StepState::Done);
    r.step(1, StepState::Running);
    r.status(if env.writable { tr!("Restaurando a versão anterior…") } else { tr!("Restaurando a versão anterior… O sistema vai pedir a senha de administrador.") });
    replace(env, &backup.file, &backup.sha256, r).await?;
    r.log(&tr!("Versão {} restaurada em “{}”.", backup.version, env.exe.display()));
    r.step(1, StepState::Done);
    Ok(Installed { version: backup.version.clone() })
}

// ----------------------------------------------------------------------
// Código-fonte
// ----------------------------------------------------------------------

/// O repositório aponta para o projeto oficial?
pub fn is_official_remote(url: &str) -> bool {
    let u = url.trim().trim_end_matches('/').to_lowercase();
    let u = u.strip_suffix(".git").unwrap_or(&u);
    matches!(
        u,
        "https://github.com/fabriciopolito/colunas" | "git@github.com:fabriciopolito/colunas" | "ssh://git@github.com/fabriciopolito/colunas"
    )
}

async fn update_source(env: &Env, repo: &Path, version: &str, r: &R, c: &gio::Cancellable) -> Result<Installed, Failure> {
    let git_env = || {
        vec![
            ("GIT_TERMINAL_PROMPT", OsString::from("0")),
            ("GIT_SSH_COMMAND", OsString::from("ssh -o BatchMode=yes")),
            ("LC_ALL", OsString::from("C")),
        ]
    };
    let repo_os = repo.as_os_str();
    // git -C <repo> ...
    macro_rules! git {
        ($quiet:expr, $($arg:expr),+) => {{
            let owned: Vec<OsString> = vec![$(OsString::from($arg)),+];
            let mut argv: Vec<&OsStr> = vec![os("git"), os("-C"), repo_os];
            argv.extend(owned.iter().map(|a| a.as_os_str()));
            run(&argv, Opts { env: git_env(), quiet: $quiet, silent: $quiet, ..Default::default() }, r, Some(c)).await?
        }};
    }
    let out_of = |run: &Run| run.output.trim().to_string();

    // 1. Atualizar o código
    r.step(0, StepState::Running);
    r.cancellable(true);
    r.fraction(None, "");
    r.status(tr!("Conferindo o repositório…"));
    let branch = git!(true, "symbolic-ref", "--short", "-q", "HEAD");
    if !branch.ok() {
        return Err(Failure::new(tr!("O repositório em “{}” não está numa branch (HEAD solto).", repo.display())));
    }
    let branch = out_of(&branch);
    let remote = git!(true, "config", "--get", &format!("branch.{branch}.remote"));
    if !remote.ok() {
        return Err(Failure::new(tr!("A branch “{}” não está ligada a uma branch do servidor.", branch)));
    }
    let remote = out_of(&remote);
    let url = git!(true, "remote", "get-url", &remote);
    let url = out_of(&url);
    if !is_official_remote(&url) {
        return Err(Failure::new(tr!("O repositório não aponta para o projeto oficial do Colunas ({}); a atualização foi recusada.", url)));
    }
    let status = git!(true, "status", "--porcelain", "--untracked-files=no");
    if !status.ok() {
        return Err(Failure::new(format!("{}\n{}", tr!("Não foi possível ler o estado do repositório."), status.last_lines(3))));
    }
    if !status.output.trim().is_empty() {
        return Err(Failure::new(tr!("O repositório em “{}” tem alterações locais. Para não mexer nelas, a atualização foi recusada.", repo.display())));
    }
    let old = out_of(&git!(true, "rev-parse", "HEAD"));
    r.status(tr!("Buscando a versão nova no servidor…"));
    let fetch = git!(false, "fetch", "--tags", &remote);
    if !fetch.ok() {
        return Err(Failure::new(format!("{}\n{}", tr!("Não foi possível buscar a versão nova no servidor (git fetch)."), fetch.last_lines(3))));
    }
    if !git!(true, "merge-base", "--is-ancestor", "HEAD", "@{u}").ok() {
        return Err(Failure::new(tr!("A branch “{}” tem commits que não estão no servidor; a atualização foi recusada para não mexer neles.", branch)));
    }
    let tag = format!("refs/tags/v{version}");
    if !git!(true, "rev-parse", "-q", "--verify", &format!("{tag}^{{commit}}")).ok()
        || !git!(true, "merge-base", "--is-ancestor", &tag, "@{u}").ok()
    {
        return Err(Failure::new(tr!("A versão {} ainda não está na branch “{}” do servidor.", version, branch)));
    }
    r.cancellable(false);
    let merge = git!(false, "merge", "--ff-only", "@{u}");
    if !merge.ok() {
        return Err(Failure::new(format!("{}\n{}", tr!("Não foi possível avançar o repositório para a versão nova."), merge.last_lines(3))));
    }
    r.step(0, StepState::Done);

    // 2. Compilar
    r.step(1, StepState::Running);
    r.cancellable(true);
    r.status(tr!("Compilando… isso pode levar alguns minutos."));
    let cargo = crate::update_env::find_program("cargo").unwrap_or_else(|| PathBuf::from("cargo"));
    let mut path = OsString::from(glib::home_dir().join(".cargo").join("bin"));
    if let Some(p) = std::env::var_os("PATH") {
        path.push(":");
        path.push(p);
    }
    let argv: Vec<&OsStr> = vec![cargo.as_os_str(), os("build"), os("--release")];
    let build = run(
        &argv,
        Opts { cwd: Some(repo), env: vec![("PATH", path)], unset: vec!["COLUNAS_INSTALL_KIND"], ..Default::default() },
        r,
        Some(c),
    );
    let build = build.await;
    let failure = match build {
        Ok(b) if b.ok() => None,
        Ok(b) => Some(Failure::new(build_error(&b))),
        Err(e) => Some(Failure::from(e)),
    };
    let built = repo.join("target").join("release").join("colunas");
    let failure = match failure {
        None => check_runs(&built, version, false, env).await.err(),
        f => f,
    };
    if let Some(mut f) = failure {
        // O repositório volta para onde estava: a instalação fica toda igual.
        let argv: Vec<&OsStr> = vec![os("git"), os("-C"), repo_os, os("reset"), os("--keep"), os(&old)];
        let back = run(&argv, Opts { env: git_env(), ..Default::default() }, r, None).await;
        if !matches!(back, Ok(ref b) if b.ok()) {
            f.cause.push_str(&format!("\n{}", tr!("O repositório ficou na versão nova; o programa instalado não mudou.")));
        }
        return Err(f);
    }
    r.step(1, StepState::Done);

    // 3. Instalar
    r.step(2, StepState::Running);
    install_binary(env, &built, version, r).await?;
    r.step(2, StepState::Done);
    Ok(Installed { version: version.to_string() })
}

fn build_error(out: &Run) -> String {
    let lower = out.output.to_lowercase();
    let cause = if lower.contains("pkg-config") || lower.contains("was not found in the pkg-config search path") {
        tr!("Faltam bibliotecas de desenvolvimento para compilar a nova versão.")
    } else if lower.contains("no space left") {
        tr!("Falta espaço em disco para compilar.")
    } else if lower.contains("requires rustc") || lower.contains("is not supported by the following package") || lower.contains("feature") && lower.contains("is required") {
        tr!("O Rust instalado é antigo demais para compilar a nova versão.")
    } else if lower.contains("failed to download") || lower.contains("could not resolve") || lower.contains("failed to get") {
        tr!("O cargo não conseguiu baixar as bibliotecas do projeto (sem conexão?).")
    } else {
        tr!("A compilação falhou.")
    };
    format!("{}\n{}", cause, out.last_lines(4))
}

// ----------------------------------------------------------------------
// Reiniciar
// ----------------------------------------------------------------------

/// Programa um processo pequeno que espera este terminar e abre `exe` de
/// novo (o Colunas é de instância única: a nova só pode abrir depois). Se
/// este processo não sair em 30 s, desiste sem abrir nada.
pub fn spawn_relaunch(exe: &Path) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt;
    const SCRIPT: &str = r#"pid=$1; shift; i=0
while kill -0 "$pid" 2>/dev/null; do
  i=$((i+1)); [ "$i" -gt 300 ] && exit 0
  sleep 0.1
done
exec "$@""#;
    let mut cmd = std::process::Command::new("/bin/sh");
    cmd.arg("-c").arg(SCRIPT).arg("colunas-reiniciar").arg(std::process::id().to_string()).arg(exe);
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    crate::i18n::prepare_command(&mut cmd);
    // SAFETY: setsid só cria uma sessão nova para o filho; seguro entre fork e exec.
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    cmd.spawn().map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(name: &str) -> Asset {
        Asset { name: name.into(), url: format!("{OFFICIAL_DOWNLOADS}v0.12.0/{name}"), size: 1000 }
    }

    fn release() -> Vec<Asset> {
        [
            "colunas_0.12.0_amd64.deb",
            "colunas-0.12.0-1.x86_64.rpm",
            "colunas-0.12.0-1-x86_64.pkg.tar.zst",
            "colunas-0.12.0-linux-x86_64.tar.gz",
            "SHA256SUMS",
            "SHA256SUMS.minisig",
        ]
        .iter()
        .map(|n| asset(n))
        .collect()
    }

    #[test]
    fn escolhe_o_arquivo_do_release() {
        let all = release();
        let name = |m: Method| pick_assets(&m, "0.12.0", &all, OFFICIAL_DOWNLOADS).map(|p| p.asset.name);
        assert_eq!(name(Method::Package(Manager::Apt)).unwrap(), "colunas_0.12.0_amd64.deb");
        assert_eq!(name(Method::Package(Manager::Zypper)).unwrap(), "colunas-0.12.0-1.x86_64.rpm");
        assert_eq!(name(Method::Package(Manager::Dnf)).unwrap(), "colunas-0.12.0-1.x86_64.rpm");
        assert_eq!(name(Method::Package(Manager::Pacman)).unwrap(), "colunas-0.12.0-1-x86_64.pkg.tar.zst");
        assert_eq!(name(Method::Binary).unwrap(), "colunas-0.12.0-linux-x86_64.tar.gz");
        // Outra versão não serve.
        assert!(pick_assets(&Method::Binary, "0.13.0", &all, OFFICIAL_DOWNLOADS).is_err());
        // Sem a assinatura, não atualiza.
        let sem: Vec<Asset> = all.iter().filter(|a| a.name != "SHA256SUMS.minisig").cloned().collect();
        assert_eq!(pick_assets(&Method::Binary, "0.12.0", &sem, OFFICIAL_DOWNLOADS), Err("SHA256SUMS.minisig".into()));
        // Endereço de fora do Release é ignorado.
        let mut fora = all.clone();
        fora[3].url = "https://exemplo.com/colunas-0.12.0-linux-x86_64.tar.gz".into();
        assert!(pick_assets(&Method::Binary, "0.12.0", &fora, OFFICIAL_DOWNLOADS).is_err());
    }

    #[test]
    fn le_a_lista_de_sha256() {
        let sums = "4225df5b7643f01a48cae86d05b6063ccd98e02a225ab69e70401e768c1c33e8  colunas_0.11.0_amd64.deb\n\
                    CCA6EE2E37027265ADE7ECA2447B65E3A5866C644BC26F67B7220DD3B96DC23E *colunas-0.11.0-linux-x86_64.tar.gz\n";
        assert_eq!(find_sum(sums, "colunas_0.11.0_amd64.deb").unwrap(), "4225df5b7643f01a48cae86d05b6063ccd98e02a225ab69e70401e768c1c33e8");
        assert_eq!(find_sum(sums, "colunas-0.11.0-linux-x86_64.tar.gz").unwrap(), "cca6ee2e37027265ade7eca2447b65e3a5866c644bc26f67b7220dd3b96dc23e");
        assert_eq!(find_sum(sums, "colunas.deb"), None);
        assert_eq!(find_sum("abc  colunas.deb", "colunas.deb"), None);
    }

    // Chave e assinaturas de teste, geradas com um par descartável (ver
    // tests/update/assinar_teste.py). A chave do Colunas é outra.
    const TEST_KEY: &str = include_str!("../tests/update/chave_teste.pub");
    const TEST_SUMS: &[u8] = include_bytes!("../tests/update/SHA256SUMS");
    const TEST_SIG: &str = include_str!("../tests/update/SHA256SUMS.minisig");
    const TEST_SIG_OTHER: &str = include_str!("../tests/update/SHA256SUMS.outra-versao.minisig");

    #[test]
    fn confere_a_assinatura() {
        let key = key_from_text(TEST_KEY).expect("chave de teste");
        assert_eq!(verify_signature(&key, TEST_SUMS, TEST_SIG, "0.12.0"), Ok(()));
        // Conteúdo alterado.
        let mut changed = TEST_SUMS.to_vec();
        changed[0] ^= 1;
        assert!(verify_signature(&key, &changed, TEST_SIG, "0.12.0").is_err());
        // Assinatura válida, mas de outra versão (repetir um Release antigo).
        assert!(verify_signature(&key, TEST_SUMS, TEST_SIG_OTHER, "0.12.0").is_err());
        assert!(verify_signature(&key, TEST_SUMS, TEST_SIG, "0.12.1").is_err());
        assert!(verify_signature(&key, TEST_SUMS, "lixo", "0.12.0").is_err());
    }

    #[test]
    fn chave_ausente_desliga() {
        assert!(key_from_text("# sem chave\n").is_none());
        assert!(key_from_text("").is_none());
    }

    #[test]
    fn le_campos_do_pacote() {
        assert_eq!(package_fields("Package: colunas\nVersion: 0.12.0\n"), (Some("colunas".into()), Some("0.12.0".into())));
        let pacman = "Name            : colunas\nVersion         : 0.12.0-1\nDescription     : x\n";
        assert_eq!(package_fields(pacman), (Some("colunas".into()), Some("0.12.0-1".into())));
        assert_eq!(crate::update_check::compare_versions("0.12.0-1", "0.12.0"), Some(std::cmp::Ordering::Equal));
    }

    #[test]
    fn remoto_oficial() {
        assert!(is_official_remote("https://github.com/fabriciopolito/colunas.git"));
        assert!(is_official_remote("https://github.com/fabriciopolito/colunas/"));
        assert!(is_official_remote("git@github.com:fabriciopolito/colunas.git"));
        assert!(is_official_remote("ssh://git@github.com/fabriciopolito/colunas"));
        assert!(!is_official_remote("https://github.com/outro/colunas.git"));
        assert!(!is_official_remote("https://github.com/fabriciopolito/colunas-fork"));
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("colunas-atualizacao-teste-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn troca_o_binario_de_uma_vez() {
        let dir = temp("troca");
        let dst = dir.join("colunas");
        let src = dir.join("novo");
        std::fs::write(&dst, b"velho").unwrap();
        std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(&src, b"novo").unwrap();
        // Um processo com o arquivo antigo aberto continua lendo o antigo.
        let mut held = std::fs::File::open(&dst).unwrap();
        replace_file(&src, &dst).unwrap();
        assert_eq!(std::fs::read(&dst).unwrap(), b"novo");
        let mut old = String::new();
        held.read_to_string(&mut old).unwrap();
        assert_eq!(old, "velho");
        assert_eq!(std::fs::metadata(&dst).unwrap().permissions().mode() & 0o777, 0o755);
        // Nada de provisório sobrando.
        let left: Vec<_> = std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()).map(|e| e.file_name()).collect();
        assert_eq!(left.len(), 2, "{left:?}");
        // Atalho no lugar do programa: recusa.
        let link = dir.join("atalho");
        std::os::unix::fs::symlink(&dst, &link).unwrap();
        assert!(replace_file(&src, &link).is_err());
        assert_eq!(std::fs::read(&dst).unwrap(), b"novo");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn guarda_a_versao_anterior() {
        let dir = temp("copia");
        let exe = dir.join("colunas");
        std::fs::write(&exe, b"programa").unwrap();
        let backup = save_backup(&exe, &dir.join("copias")).unwrap();
        assert_eq!(std::fs::read(&backup.file).unwrap(), b"programa");
        assert_eq!(backup.sha256, sha256_file(&exe).unwrap());
        let info = std::fs::read_to_string(dir.join("copias").join("info")).unwrap();
        assert!(info.contains(&format!("path={}", exe.display())));
        assert!(info.contains(&format!("version={INSTALLED}")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn extrai_so_o_programa() {
        let dir = temp("tar");
        let archive = dir.join("a.tar.gz");
        {
            let gz = flate2::write::GzEncoder::new(std::fs::File::create(&archive).unwrap(), flate2::Compression::fast());
            let mut b = tar::Builder::new(gz);
            for (path, data) in [("colunas-0.12.0-linux-x86_64/LEIA-ME.txt", &b"leia"[..]), ("colunas-0.12.0-linux-x86_64/colunas", b"ELF")] {
                let mut h = tar::Header::new_gnu();
                h.set_size(data.len() as u64);
                h.set_mode(0o644);
                h.set_cksum();
                b.append_data(&mut h, path, data).unwrap();
            }
            b.into_inner().unwrap().finish().unwrap();
        }
        let dest = dir.join("colunas.novo");
        extract_binary(&archive, "0.12.0", &dest).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"ELF");
        assert_eq!(std::fs::metadata(&dest).unwrap().permissions().mode() & 0o777, 0o755);
        // Versão errada: o programa esperado não está lá.
        assert!(extract_binary(&archive, "0.13.0", &dir.join("outro")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Os scripts do root rodam aqui como usuário comum, numa pasta de teste.
    #[test]
    fn script_de_troca_confere_o_hash() {
        let dir = temp("script");
        let dst = dir.join("colunas");
        let new = dir.join("novo");
        std::fs::write(&dst, b"velho").unwrap();
        std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(&new, b"novo").unwrap();
        let sha = sha256_file(&new).unwrap();
        let run = |sum: &str, target: &Path| {
            std::process::Command::new("/bin/sh")
                .arg("-c").arg(SCRIPT_BINARY).arg("t")
                .arg(&new).arg(sum).arg(target)
                .status().unwrap().code()
        };
        assert_eq!(run(&"0".repeat(64), &dst), Some(91));
        assert_eq!(std::fs::read(&dst).unwrap(), b"velho");
        assert_eq!(run(&sha, &dst), Some(0));
        assert_eq!(std::fs::read(&dst).unwrap(), b"novo");
        assert_eq!(std::fs::metadata(&dst).unwrap().permissions().mode() & 0o777, 0o755);
        let link = dir.join("atalho");
        std::os::unix::fs::symlink(&dst, &link).unwrap();
        assert_eq!(run(&sha, &link), Some(92));
        let left = std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()).filter(|e| e.file_name().to_string_lossy().starts_with(".colunas")).count();
        assert_eq!(left, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[derive(Default)]
    struct Log(std::cell::RefCell<Vec<String>>);

    impl Report for Log {
        fn step(&self, index: usize, state: StepState) {
            self.0.borrow_mut().push(format!("etapa {index} {state:?}"));
        }
        fn status(&self, text: &str) {
            self.0.borrow_mut().push(text.to_string());
        }
        fn fraction(&self, _: Option<f64>, _: &str) {}
        fn log(&self, line: &str) {
            self.0.borrow_mut().push(line.to_string());
        }
        fn cancellable(&self, _: bool) {}
    }

    /// Release falso numa pasta (lido pelo curl com file://), assinado com
    /// uma chave descartável: baixa, confere, extrai, guarda a cópia e troca
    /// um "programa instalado" numa pasta de teste.
    /// Precisa do `target/debug/colunas` e do python3 com `cryptography`:
    ///   cargo build && cargo test atualiza_binario -- --ignored
    #[test]
    #[ignore]
    fn atualiza_binario_de_ponta_a_ponta() {
        let root = temp("ponta");
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        let built = manifest.join("target/debug/colunas");
        assert!(built.is_file(), "rode cargo build antes");
        let v = INSTALLED;
        let rel = root.join("release");
        std::fs::create_dir_all(&rel).unwrap();
        // .tar.gz como o do Release, com o binário de verdade.
        let tgz = rel.join(format!("colunas-{v}-linux-x86_64.tar.gz"));
        {
            let gz = flate2::write::GzEncoder::new(std::fs::File::create(&tgz).unwrap(), flate2::Compression::fast());
            let mut b = tar::Builder::new(gz);
            b.append_path_with_name(&built, format!("colunas-{v}-linux-x86_64/colunas")).unwrap();
            b.into_inner().unwrap().finish().unwrap();
        }
        let sums = format!("{}  {}\n", sha256_file(&tgz).unwrap(), tgz.file_name().unwrap().to_string_lossy());
        std::fs::write(rel.join("SHA256SUMS"), sums).unwrap();
        let script = manifest.join("tests/update/assinar_teste.py");
        let py = |args: &[&OsStr]| {
            assert!(std::process::Command::new("python3").arg("-I").arg(&script).args(args).status().unwrap().success());
        };
        let keys = root.join("chaves");
        std::fs::create_dir_all(&keys).unwrap();
        py(&[os("chave"), keys.as_os_str()]);
        let sums_path = rel.join("SHA256SUMS");
        py(&[os("assinar"), keys.as_os_str(), sums_path.as_os_str(), os(&format!("colunas {v}"))]);
        let pubkey = std::fs::read_to_string(keys.join("chave_teste.pub")).unwrap();
        let pubkey = pubkey.lines().nth(1).unwrap().to_string();
        std::env::set_var("COLUNAS_UPDATE_TEST_KEY", &pubkey);
        std::env::set_var("COLUNAS_UPDATE_TEST_SERVER", format!("file://{}", rel.display()));

        let assets: Vec<Asset> = ["SHA256SUMS", "SHA256SUMS.minisig", &tgz.file_name().unwrap().to_string_lossy()]
            .iter()
            .map(|n| Asset {
                name: n.to_string(),
                url: format!("file://{}/{n}", rel.display()),
                size: std::fs::metadata(rel.join(n)).unwrap().len(),
            })
            .collect();

        // "Programa instalado": um arquivo qualquer que será trocado.
        let bin_dir = root.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let exe = bin_dir.join("colunas");
        std::fs::write(&exe, b"#!/bin/sh\necho velho\n").unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        let env = Env {
            distro: "teste".into(),
            arch: "x86_64",
            glibc: None,
            exe: exe.clone(),
            replaced: false,
            method: Some(Method::Binary),
            writable: true,
            blocker: None,
            backup: None,
        };
        let log = Rc::new(Log::default());
        let r: R = log.clone();
        let c = gio::Cancellable::new();
        let result = glib::MainContext::default().block_on(update(&env, v, &assets, &r, &c));
        let lines = log.0.borrow().join("\n");
        assert!(result.is_ok(), "{:?}\n{lines}", result.err());
        assert_eq!(sha256_file(&exe).unwrap(), sha256_file(&built).unwrap(), "{lines}");
        let backup = crate::update_env::backup_dir().join("colunas");
        assert_eq!(std::fs::read(&backup).unwrap(), b"#!/bin/sh\necho velho\n");

        // Assinatura adulterada: recusa e não mexe em nada.
        std::fs::write(&exe, b"#!/bin/sh\necho velho\n").unwrap();
        let mut sums = std::fs::read(rel.join("SHA256SUMS")).unwrap();
        sums[0] = if sums[0] == b'0' { b'1' } else { b'0' };
        std::fs::write(rel.join("SHA256SUMS"), &sums).unwrap();
        let result = glib::MainContext::default().block_on(update(&env, v, &assets, &r, &c));
        let f = result.err().expect("deveria recusar");
        assert_eq!(f.after, After::Untouched);
        assert!(f.cause.contains("assinatura") || f.cause.contains("signature"), "{}", f.cause);
        assert_eq!(std::fs::read(&exe).unwrap(), b"#!/bin/sh\necho velho\n");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Código-fonte num clone de teste (`COLUNAS_TEST_REPO`, ligado ao
    /// repositório oficial e atrás da `COLUNAS_TEST_VERSION`): se o novo
    /// programa não passar na conferência, o repositório volta para onde
    /// estava e o "programa instalado" não muda. Usa a rede e compila tudo.
    #[test]
    #[ignore]
    fn codigo_fonte_volta_o_repositorio_se_falhar() {
        let repo = PathBuf::from(std::env::var("COLUNAS_TEST_REPO").expect("COLUNAS_TEST_REPO"));
        let version = std::env::var("COLUNAS_TEST_VERSION").expect("COLUNAS_TEST_VERSION");
        let head = || {
            let out = std::process::Command::new("git").arg("-C").arg(&repo).args(["rev-parse", "HEAD"]).output().unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        let before = head();
        let dir = temp("fonte");
        let exe = dir.join("colunas");
        std::fs::write(&exe, b"velho").unwrap();
        let env = Env {
            distro: "teste".into(),
            arch: "x86_64",
            glibc: None,
            exe: exe.clone(),
            replaced: false,
            method: Some(Method::Source { repo: repo.clone() }),
            writable: true,
            blocker: None,
            backup: None,
        };
        let log = Rc::new(Log::default());
        let r: R = log.clone();
        let result = glib::MainContext::default().block_on(update(&env, &version, &[], &r, &gio::Cancellable::new()));
        let lines = log.0.borrow().iter().filter(|l| !l.starts_with("   Compiling")).cloned().collect::<Vec<_>>().join("\n");
        eprintln!("{lines}");
        let f = result.err().expect("deveria falhar na conferência da versão");
        eprintln!("CAUSA: {}", f.cause);
        assert_eq!(f.after, After::Untouched);
        assert_eq!(head(), before, "o repositório deveria ter voltado");
        assert_eq!(std::fs::read(&exe).unwrap(), b"velho");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn script_de_pacote_recusa_hash_errado() {
        // Só a parte antes do gerenciador: hash errado sai com 91 sem instalar.
        let dir = temp("pacote");
        let pkg = dir.join("x.deb");
        std::fs::write(&pkg, b"pacote").unwrap();
        let code = std::process::Command::new("/bin/sh")
            .arg("-c").arg(SCRIPT_PACKAGE).arg("t")
            .arg(&pkg).arg("0".repeat(64)).arg("apt").arg(".deb")
            .status().unwrap().code();
        assert_eq!(code, Some(91));
        let code = std::process::Command::new("/bin/sh")
            .arg("-c").arg(SCRIPT_PACKAGE).arg("t")
            .arg(&pkg).arg("0".repeat(64)).arg("apt").arg(".sh")
            .status().unwrap().code();
        assert_eq!(code, Some(95));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
