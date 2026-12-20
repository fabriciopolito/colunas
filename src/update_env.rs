//! Como este Colunas foi instalado, para a atualização automática seguir o
//! mesmo caminho (ver `update_install`).
//!
//! Duas fontes, que precisam concordar:
//! - O tipo gravado na compilação (`COLUNAS_INSTALL_KIND`): os pacotes do
//!   Release são compilados com "deb", "rpm", "arch" ou "tarball". Sem a
//!   variável, é um Colunas compilado do código-fonte.
//! - O sistema, na hora: quem é o dono do arquivo do programa (`dpkg-query`,
//!   `rpm`, `pacman`), se a pasta aceita escrita, a distribuição
//!   (`os-release`), a arquitetura e a glibc.
//!
//! Na dúvida, não há atualização automática: fica só a página do Release.
//! Tudo aqui é só leitura e roda fora da thread da interface.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Tipo de instalação gravado na compilação.
pub const BUILD_KIND: Option<&str> = option_env!("COLUNAS_INSTALL_KIND");

/// Arquivo que o `install.sh` grava: onde está o repositório e para onde o
/// programa foi copiado. Fica em `~/.local/share/colunas/`.
pub const SOURCE_MARKER: &str = "instalacao-codigo-fonte";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Manager {
    Apt,
    Dnf,
    Zypper,
    Pacman,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Method {
    /// Pacote do sistema, registrado como "colunas" no gerenciador.
    Package(Manager),
    /// Binário do arquivo .tar.gz do Release, copiado à mão.
    Binary,
    /// Compilado pelo `install.sh` a partir de um clone do repositório.
    Source { repo: PathBuf },
}

/// Por que não dá para atualizar sozinho. O texto é montado na interface
/// (`update_check`), no idioma escolhido.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Blocker {
    /// Só há pacotes para x86_64.
    Arch(String),
    /// Veio de um pacote, mas o arquivo não está registrado no gerenciador
    /// (ex.: um .deb extraído à mão).
    NotRegistered(&'static str),
    /// O gerenciador de pacotes do tipo gravado não está no sistema.
    NoManager(&'static str),
    /// Binário avulso, mas o arquivo pertence a um pacote do sistema.
    OwnedBy(String),
    /// Rodando de dentro de `target/` (compilação de desenvolvimento).
    BuildDir,
    /// Compilado do código-fonte sem o `install.sh` (ou de outro lugar).
    SourceUnknown,
    /// Falta um programa necessário (curl/wget, pkexec, git, cargo).
    MissingTool(&'static str),
    /// Esta compilação não traz a chave para conferir a assinatura.
    NoKey,
}

/// Cópia da versão anterior, guardada antes de trocar um binário.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Backup {
    pub file: PathBuf,
    pub version: String,
    pub sha256: String,
}

#[derive(Clone, Debug)]
pub struct Env {
    /// Nome da distribuição (PRETTY_NAME do os-release).
    pub distro: String,
    pub arch: &'static str,
    pub glibc: Option<String>,
    /// Caminho do programa em execução.
    pub exe: PathBuf,
    /// O arquivo do programa já foi trocado depois que este processo abriu
    /// (atualização instalada, falta reiniciar).
    pub replaced: bool,
    /// `None`: não foi possível identificar com segurança.
    pub method: Option<Method>,
    /// A pasta do programa aceita escrita deste usuário.
    pub writable: bool,
    pub blocker: Option<Blocker>,
    /// Versão anterior guardada para este mesmo caminho.
    pub backup: Option<Backup>,
}

impl Env {
    /// Pode atualizar sozinho.
    pub fn can_update(&self) -> bool {
        self.method.is_some() && self.blocker.is_none() && !self.replaced
    }

    /// Precisa da senha do administrador para instalar.
    pub fn needs_admin(&self) -> bool {
        match self.method {
            Some(Method::Package(_)) => true,
            Some(_) => !self.writable,
            None => false,
        }
    }
}

/// Pasta das cópias da versão anterior.
pub fn backup_dir() -> PathBuf {
    gtk::glib::user_data_dir().join("colunas").join("atualizacao-anterior")
}

/// Identifica o ambiente. Roda programas do sistema: chamar fora da thread
/// da interface.
pub fn detect(has_key: bool) -> Env {
    let (exe, replaced) = current_exe();
    let writable = exe.parent().map(dir_writable).unwrap_or(false);
    let os = read_os_release();
    let mut env = Env {
        distro: os_field(&os, "PRETTY_NAME").or_else(|| os_field(&os, "NAME")).unwrap_or_else(|| "Linux".into()),
        arch: std::env::consts::ARCH,
        glibc: glibc_version(),
        exe: exe.clone(),
        replaced,
        method: None,
        writable,
        blocker: None,
        backup: None,
    };
    let (method, blocker) = identify(BUILD_KIND, &exe, &os, &System);
    env.method = method;
    env.blocker = blocker.or_else(|| match &env.method {
        Some(Method::Source { .. }) => None,
        Some(_) if !has_key => Some(Blocker::NoKey),
        Some(_) if env.arch != "x86_64" => Some(Blocker::Arch(env.arch.to_string())),
        _ => None,
    });
    if env.blocker.is_none() {
        env.blocker = missing_tool(env.method.as_ref(), env.needs_admin(), &System);
    }
    if matches!(env.method, Some(Method::Binary | Method::Source { .. })) {
        env.backup = read_backup(&backup_dir(), &exe);
    }
    env
}

/// O que o sistema responde. Separado para os testes.
pub trait Probe {
    fn has(&self, program: &str) -> bool;
    /// Saída do programa, se terminou com sucesso.
    fn output(&self, argv: &[&str]) -> Option<String>;
    fn is_file(&self, path: &Path) -> bool;
    fn read(&self, path: &Path) -> Option<String>;
}

struct System;

impl Probe for System {
    fn has(&self, program: &str) -> bool {
        find_program(program).is_some()
    }
    fn output(&self, argv: &[&str]) -> Option<String> {
        let out = Command::new(argv[0])
            .args(&argv[1..])
            .env("LC_ALL", "C")
            .stdin(std::process::Stdio::null())
            .output()
            .ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    }
    fn is_file(&self, path: &Path) -> bool {
        path.is_file()
    }
    fn read(&self, path: &Path) -> Option<String> {
        std::fs::read_to_string(path).ok()
    }
}

/// Procura um programa no PATH (e o `cargo` também em `~/.cargo/bin`, que
/// muitas vezes não está no PATH de quem abre pelo menu).
pub fn find_program(program: &str) -> Option<PathBuf> {
    if let Some(p) = gtk::glib::find_program_in_path(program) {
        return Some(p);
    }
    if program == "cargo" {
        let p = gtk::glib::home_dir().join(".cargo").join("bin").join("cargo");
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// Caminho do programa em execução. Depois de trocado, o Linux mostra
/// "… (deleted)" no fim: aí o caminho é o mesmo, sem o sufixo.
fn current_exe() -> (PathBuf, bool) {
    let raw = std::fs::read_link("/proc/self/exe")
        .or_else(|_| std::env::current_exe())
        .unwrap_or_else(|_| PathBuf::from("colunas"));
    split_deleted(&raw)
}

fn split_deleted(raw: &Path) -> (PathBuf, bool) {
    let text = raw.to_string_lossy();
    match text.strip_suffix(" (deleted)") {
        Some(clean) => (PathBuf::from(clean), true),
        None => (raw.to_path_buf(), false),
    }
}

/// Decide o método a partir do tipo gravado na compilação e do que o
/// sistema diz sobre o arquivo.
pub fn identify(kind: Option<&str>, exe: &Path, os: &[(String, String)], p: &dyn Probe) -> (Option<Method>, Option<Blocker>) {
    let exe_s = exe.to_string_lossy();
    match kind {
        Some("deb") => {
            if !p.has("dpkg-query") {
                return (None, Some(Blocker::NoManager("dpkg")));
            }
            if !owned_by_colunas(p.output(&["dpkg-query", "-S", &exe_s]).as_deref(), Owner::Dpkg) {
                return (None, Some(Blocker::NotRegistered(".deb")));
            }
            if !p.has("apt-get") {
                return (None, Some(Blocker::NoManager("apt-get")));
            }
            (Some(Method::Package(Manager::Apt)), None)
        }
        Some("rpm") => {
            if !p.has("rpm") {
                return (None, Some(Blocker::NoManager("rpm")));
            }
            let out = p.output(&["rpm", "-qf", "--queryformat", "%{NAME}\n", &exe_s]);
            if !owned_by_colunas(out.as_deref(), Owner::Plain) {
                return (None, Some(Blocker::NotRegistered(".rpm")));
            }
            match rpm_manager(os, p) {
                Some(m) => (Some(Method::Package(m)), None),
                None => (None, Some(Blocker::NoManager("zypper / dnf"))),
            }
        }
        Some("arch") => {
            if !p.has("pacman") {
                return (None, Some(Blocker::NoManager("pacman")));
            }
            if !owned_by_colunas(p.output(&["pacman", "-Qqo", &exe_s]).as_deref(), Owner::Plain) {
                return (None, Some(Blocker::NotRegistered(".pkg.tar.zst")));
            }
            (Some(Method::Package(Manager::Pacman)), None)
        }
        Some("tarball") => match package_owner(exe, p) {
            Some(owner) => (None, Some(Blocker::OwnedBy(owner))),
            None => (Some(Method::Binary), None),
        },
        _ => {
            if in_build_dir(exe) {
                return (None, Some(Blocker::BuildDir));
            }
            let marker = gtk::glib::user_data_dir().join("colunas").join(SOURCE_MARKER);
            match p.read(&marker).and_then(|text| source_repo(&text, exe, p)) {
                Some(repo) => (Some(Method::Source { repo }), None),
                None => (None, Some(Blocker::SourceUnknown)),
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Owner {
    /// "colunas: /usr/bin/colunas" (vários pacotes separados por ", ").
    Dpkg,
    /// Um nome por linha.
    Plain,
}

fn owned_by_colunas(out: Option<&str>, kind: Owner) -> bool {
    owners(out, kind).iter().any(|n| n == "colunas")
}

fn owners(out: Option<&str>, kind: Owner) -> Vec<String> {
    let Some(out) = out else { return Vec::new() };
    let mut names = Vec::new();
    for line in out.lines() {
        match kind {
            Owner::Dpkg => {
                let Some((pkgs, _)) = line.split_once(": ") else { continue };
                for name in pkgs.split(", ") {
                    // "colunas:amd64" → "colunas"
                    names.push(name.split(':').next().unwrap_or("").trim().to_string());
                }
            }
            Owner::Plain => {
                let name = line.trim();
                if !name.is_empty() && !name.contains(' ') {
                    names.push(name.to_string());
                }
            }
        }
    }
    names.retain(|n| !n.is_empty());
    names
}

/// Algum gerenciador de pacotes diz que o arquivo é dele?
fn package_owner(exe: &Path, p: &dyn Probe) -> Option<String> {
    let exe = exe.to_string_lossy();
    let queries: [(&str, Vec<&str>, Owner); 3] = [
        ("dpkg-query", vec!["dpkg-query", "-S", &exe], Owner::Dpkg),
        ("rpm", vec!["rpm", "-qf", "--queryformat", "%{NAME}\n", &exe], Owner::Plain),
        ("pacman", vec!["pacman", "-Qqo", &exe], Owner::Plain),
    ];
    for (program, argv, kind) in queries {
        if p.has(program) {
            if let Some(name) = owners(p.output(&argv).as_deref(), kind).into_iter().next() {
                return Some(name);
            }
        }
    }
    None
}

/// zypper no openSUSE, dnf no Fedora e parecidos; senão, o que existir.
fn rpm_manager(os: &[(String, String)], p: &dyn Probe) -> Option<Manager> {
    let family = format!(
        "{} {}",
        os_field(os, "ID").unwrap_or_default(),
        os_field(os, "ID_LIKE").unwrap_or_default()
    )
    .to_lowercase();
    let zypper = p.has("zypper");
    let dnf = p.has("dnf");
    if family.contains("suse") && zypper {
        return Some(Manager::Zypper);
    }
    if ["fedora", "rhel", "centos"].iter().any(|f| family.contains(f)) && dnf {
        return Some(Manager::Dnf);
    }
    if zypper {
        Some(Manager::Zypper)
    } else if dnf {
        Some(Manager::Dnf)
    } else {
        None
    }
}

fn in_build_dir(exe: &Path) -> bool {
    let parent = exe.parent();
    let profile = parent.and_then(|d| d.file_name()).map(|n| n.to_string_lossy().into_owned());
    let target = parent.and_then(|d| d.parent()).and_then(|d| d.file_name());
    matches!(profile.as_deref(), Some("release" | "debug")) && target.map(|t| t == "target").unwrap_or(false)
}

/// Lê o arquivo do `install.sh` (linhas `repo=` e `bin=`) e confere que ele
/// fala deste programa e de um clone do Colunas.
fn source_repo(text: &str, exe: &Path, p: &dyn Probe) -> Option<PathBuf> {
    let field = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(key).and_then(|v| v.strip_prefix('=')))
            .map(|v| PathBuf::from(v.trim_end_matches(['\r', '\n'])))
    };
    let repo = field("repo")?;
    let bin = field("bin")?;
    let same = |a: &Path, b: &Path| {
        a == b || matches!((std::fs::canonicalize(a), std::fs::canonicalize(b)), (Ok(x), Ok(y)) if x == y)
    };
    if !repo.is_absolute() || !same(&bin, exe) {
        return None;
    }
    let cargo = p.read(&repo.join("Cargo.toml"))?;
    let is_colunas = cargo.lines().any(|l| l.split_whitespace().collect::<String>() == "name=\"colunas\"");
    let has_git = p.is_file(&repo.join(".git").join("HEAD")) || p.is_file(&repo.join(".git"));
    (is_colunas && has_git).then_some(repo)
}

/// Programas que faltam para atualizar deste jeito.
fn missing_tool(method: Option<&Method>, admin: bool, p: &dyn Probe) -> Option<Blocker> {
    let method = method?;
    match method {
        Method::Source { .. } => {
            if !p.has("git") {
                return Some(Blocker::MissingTool("git"));
            }
            if find_program("cargo").is_none() && !p.has("cargo") {
                return Some(Blocker::MissingTool("cargo"));
            }
        }
        _ => {
            if !p.has("curl") && !p.has("wget") {
                return Some(Blocker::MissingTool("curl / wget"));
            }
            if !p.has("sha256sum") {
                return Some(Blocker::MissingTool("sha256sum"));
            }
        }
    }
    if admin && !p.has("pkexec") {
        return Some(Blocker::MissingTool("pkexec"));
    }
    None
}

fn dir_writable(dir: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else { return false };
    // SAFETY: caminho terminado em zero, válido durante a chamada.
    unsafe { libc::access(c.as_ptr(), libc::W_OK) == 0 }
}

fn glibc_version() -> Option<String> {
    // SAFETY: devolve um texto estático da própria glibc.
    let ptr = unsafe { libc::gnu_get_libc_version() };
    if ptr.is_null() {
        return None;
    }
    let text = unsafe { std::ffi::CStr::from_ptr(ptr) };
    Some(text.to_string_lossy().into_owned())
}

fn read_os_release() -> Vec<(String, String)> {
    let text = std::fs::read_to_string("/etc/os-release")
        .or_else(|_| std::fs::read_to_string("/usr/lib/os-release"))
        .unwrap_or_default();
    parse_os_release(&text)
}

pub fn parse_os_release(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|l| {
            let (k, v) = l.trim().split_once('=')?;
            if k.starts_with('#') {
                return None;
            }
            let v = v.trim();
            let v = v
                .strip_prefix('"')
                .and_then(|v| v.strip_suffix('"'))
                .or_else(|| v.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
                .unwrap_or(v);
            Some((k.to_string(), v.replace("\\\"", "\"")))
        })
        .collect()
}

fn os_field(os: &[(String, String)], key: &str) -> Option<String> {
    os.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone()).filter(|v| !v.is_empty())
}

/// Cópia guardada da versão anterior, se for deste mesmo caminho.
pub fn read_backup(dir: &Path, exe: &Path) -> Option<Backup> {
    let info = std::fs::read_to_string(dir.join("info")).ok()?;
    let field = |key: &str| info.lines().find_map(|l| l.strip_prefix(key).and_then(|v| v.strip_prefix('='))).map(str::to_string);
    let file = dir.join("colunas");
    if PathBuf::from(field("path")?) != exe || !file.is_file() {
        return None;
    }
    let version = field("version")?;
    let sha256 = field("sha256")?;
    if version == env!("CARGO_PKG_VERSION") || sha256.len() != 64 {
        return None;
    }
    Some(Backup { file, version, sha256 })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, HashSet};

    #[derive(Default)]
    struct Fake {
        programs: HashSet<&'static str>,
        outputs: HashMap<String, String>,
        files: HashMap<PathBuf, String>,
    }

    impl Probe for Fake {
        fn has(&self, program: &str) -> bool {
            self.programs.contains(program)
        }
        fn output(&self, argv: &[&str]) -> Option<String> {
            self.outputs.get(&argv.join(" ")).cloned()
        }
        fn is_file(&self, path: &Path) -> bool {
            self.files.contains_key(path)
        }
        fn read(&self, path: &Path) -> Option<String> {
            self.files.get(path).cloned()
        }
    }

    fn fake(programs: &[&'static str]) -> Fake {
        Fake { programs: programs.iter().copied().collect(), ..Default::default() }
    }

    fn os(id: &str, like: &str) -> Vec<(String, String)> {
        vec![("ID".into(), id.into()), ("ID_LIKE".into(), like.into())]
    }

    #[test]
    fn pacote_deb_registrado() {
        let mut p = fake(&["dpkg-query", "apt-get"]);
        p.outputs.insert("dpkg-query -S /usr/bin/colunas".into(), "colunas: /usr/bin/colunas\n".into());
        let exe = Path::new("/usr/bin/colunas");
        assert_eq!(identify(Some("deb"), exe, &os("linuxmint", "ubuntu debian"), &p), (Some(Method::Package(Manager::Apt)), None));
        // .deb extraído à mão: o dpkg não conhece o arquivo.
        let p2 = fake(&["dpkg-query", "apt-get"]);
        assert_eq!(identify(Some("deb"), exe, &[], &p2), (None, Some(Blocker::NotRegistered(".deb"))));
        // Arquivo de outro pacote não conta.
        let mut p3 = fake(&["dpkg-query", "apt-get"]);
        p3.outputs.insert("dpkg-query -S /usr/bin/colunas".into(), "colunas-fork:amd64: /usr/bin/colunas\n".into());
        assert_eq!(identify(Some("deb"), exe, &[], &p3).0, None);
    }

    #[test]
    fn pacote_rpm_escolhe_o_gerenciador() {
        let mut p = fake(&["rpm", "zypper", "dnf"]);
        p.outputs.insert("rpm -qf --queryformat %{NAME}\n /usr/bin/colunas".into(), "colunas\n".into());
        let exe = Path::new("/usr/bin/colunas");
        assert_eq!(identify(Some("rpm"), exe, &os("opensuse-tumbleweed", "opensuse suse"), &p).0, Some(Method::Package(Manager::Zypper)));
        assert_eq!(identify(Some("rpm"), exe, &os("fedora", ""), &p).0, Some(Method::Package(Manager::Dnf)));
        // "não pertence a nenhum pacote" sai com erro: sem saída.
        let p2 = fake(&["rpm", "zypper"]);
        assert_eq!(identify(Some("rpm"), exe, &[], &p2).1, Some(Blocker::NotRegistered(".rpm")));
    }

    #[test]
    fn pacote_arch() {
        let mut p = fake(&["pacman"]);
        p.outputs.insert("pacman -Qqo /usr/bin/colunas".into(), "colunas\n".into());
        assert_eq!(identify(Some("arch"), Path::new("/usr/bin/colunas"), &[], &p).0, Some(Method::Package(Manager::Pacman)));
        assert_eq!(identify(Some("arch"), Path::new("/usr/bin/colunas"), &[], &fake(&[])).1, Some(Blocker::NoManager("pacman")));
    }

    #[test]
    fn binario_avulso() {
        let exe = Path::new("/home/a/.local/bin/colunas");
        assert_eq!(identify(Some("tarball"), exe, &[], &fake(&["dpkg-query"])), (Some(Method::Binary), None));
        // O arquivo é de um pacote: não troca por baixo do gerenciador.
        let mut p = fake(&["dpkg-query"]);
        p.outputs.insert(format!("dpkg-query -S {}", exe.display()), "outro: /home/a/.local/bin/colunas".into());
        assert_eq!(identify(Some("tarball"), exe, &[], &p).1, Some(Blocker::OwnedBy("outro".into())));
    }

    #[test]
    fn codigo_fonte() {
        let exe = Path::new("/src/colunas/target/release/colunas");
        assert_eq!(identify(None, exe, &[], &fake(&[])).1, Some(Blocker::BuildDir));
        assert_eq!(identify(None, Path::new("/home/a/.local/bin/colunas"), &[], &fake(&[])).1, Some(Blocker::SourceUnknown));

        let mut p = fake(&[]);
        p.files.insert("/src/colunas/Cargo.toml".into(), "[package]\nname = \"colunas\"\n".into());
        p.files.insert("/src/colunas/.git/HEAD".into(), "ref: refs/heads/main\n".into());
        let exe = Path::new("/home/a/.local/bin/colunas");
        assert_eq!(source_repo("repo=/src/colunas\nbin=/home/a/.local/bin/colunas\n", exe, &p), Some("/src/colunas".into()));
        // Outro binário, caminho relativo ou outro projeto: não.
        assert_eq!(source_repo("repo=/src/colunas\nbin=/opt/colunas\n", exe, &p), None);
        assert_eq!(source_repo("repo=src/colunas\nbin=/home/a/.local/bin/colunas\n", exe, &p), None);
        p.files.insert("/src/colunas/Cargo.toml".into(), "[package]\nname = \"outro\"\n".into());
        assert_eq!(source_repo("repo=/src/colunas\nbin=/home/a/.local/bin/colunas\n", exe, &p), None);
    }

    #[test]
    fn programas_que_faltam() {
        let pkg = Method::Package(Manager::Apt);
        assert_eq!(missing_tool(Some(&pkg), true, &fake(&["curl", "sha256sum"])), Some(Blocker::MissingTool("pkexec")));
        assert_eq!(missing_tool(Some(&pkg), true, &fake(&["wget", "sha256sum", "pkexec"])), None);
        assert_eq!(missing_tool(Some(&Method::Binary), false, &fake(&["sha256sum"])), Some(Blocker::MissingTool("curl / wget")));
        assert_eq!(missing_tool(Some(&Method::Binary), false, &fake(&["curl", "sha256sum"])), None);
    }

    #[test]
    fn caminho_trocado() {
        assert_eq!(split_deleted(Path::new("/usr/bin/colunas (deleted)")), ("/usr/bin/colunas".into(), true));
        assert_eq!(split_deleted(Path::new("/usr/bin/colunas")), ("/usr/bin/colunas".into(), false));
    }

    #[test]
    fn le_os_release() {
        let os = parse_os_release("NAME=\"Linux Mint\"\nPRETTY_NAME='Linux Mint 22.1'\nID=linuxmint\n# x=y\n");
        assert_eq!(os_field(&os, "PRETTY_NAME").as_deref(), Some("Linux Mint 22.1"));
        assert_eq!(os_field(&os, "ID").as_deref(), Some("linuxmint"));
        assert_eq!(os_field(&os, "VERSION"), None);
    }
}
