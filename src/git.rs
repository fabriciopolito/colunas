//! Projetos Git: reconhecer a pasta aberta e ler o estado do repositório,
//! só para consultar (nada aqui escreve no repositório).
//!
//! 1. **Reconhecer é só ler arquivos pequenos**, fora da thread da
//!    interface: procura `.git` subindo as pastas (sem passar para outro
//!    disco, como o Git) e lê o `HEAD` para saber o branch. Nenhuma
//!    configuração do projeto é lida. Pastas de servidores (GVfs) ficam de fora.
//! 2. **O resto é lido num processo filho** (o próprio programa, chamado
//!    com [`CHILD_FLAG`]), com a libgit2 embutida, limite de memória e de
//!    CPU e prazo. Um repositório danificado ou feito para travar derruba
//!    só o filho.
//! 3. **Nada do projeto é executado.** O programa `git` não é usado: ele
//!    roda comandos que a configuração do repositório manda (por exemplo
//!    `core.fsmonitor`, até num simples `git status`). A libgit2 não roda
//!    hooks, filtros externos nem fsmonitor, e o índice não é regravado.
//! 4. **A saída do filho é texto simples**, linha a linha, conferida pelo
//!    principal em formato e tamanho ([`decode_status`]).

use std::ffi::OsStr;
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

use crate::location::MountPoint;

pub const CHILD_FLAG: &str = "--colunas-git-info";
/// O que o filho lê: branch, último commit e arquivos alterados.
pub const PART_STATUS: &str = "status";
/// Um arquivo como está no último commit (para comparar com a pasta).
pub const PART_HEAD_FILE: &str = "head-file";
/// Um arquivo como está na versão preparada (o índice), para comparar com
/// o último commit.
pub const PART_INDEX_FILE: &str = "index-file";
/// O branch de origem: nome, à frente/atrás e a última busca no servidor.
/// Separado do status, com prazo próprio: num histórico enorme, contar os
/// commits pode demorar e não deve atrasar a lista de alterações.
pub const PART_UPSTREAM: &str = "upstream";
/// Maior saída aceita do upstream.
pub const MAX_UPSTREAM_OUTPUT: usize = 4096;
/// Primeira linha da saída do upstream.
const UPSTREAM_MAGIC: &str = "colunas-git-upstream 1";
/// Maior arquivo comparado (o mesmo limite de Comparar arquivos).
pub const MAX_FILE_BYTES: u64 = 20 * 1024 * 1024;
/// Quantos bytes do começo olhar para saber se é binário (como Comparar arquivos).
pub const BINARY_PROBE: usize = 8000;
/// Primeira linha da saída do head-file e do index-file.
const FILE_MAGIC: &[u8] = b"colunas-git-file 1\n";

const CHILD_MEMORY_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const CHILD_CPU_SECONDS: u64 = 25;

/// Mais arquivos alterados que isso: lista só os primeiros, com aviso.
pub const MAX_ENTRIES: usize = 1000;
/// Maior caminho (já codificado) de um item da lista.
const MAX_PATH_TEXT: usize = 8192;
/// Maior resumo de commit mostrado.
pub(crate) const MAX_SUMMARY: usize = 500;
/// Maior nome de autor mostrado.
pub(crate) const MAX_AUTHOR: usize = 200;
/// Maior mensagem de commit mostrada (na dica), em caracteres e linhas.
const MAX_MESSAGE: usize = 4000;
const MAX_MESSAGE_LINES: usize = 40;
/// Maior saída aceita do filho.
pub const MAX_OUTPUT: usize = 9 * 1024 * 1024;
/// Primeira linha da saída do filho (formato e versão).
const STATUS_MAGIC: &str = "colunas-git-status 4";

/// Maior nome mostrado (branch ou pasta do projeto).
pub(crate) const MAX_NAME: usize = 256;
/// Quantas pastas subir procurando o `.git`.
const MAX_DEPTH: usize = 256;
/// Tamanho máximo dos arquivos `.git` (de worktree) e `HEAD`.
const MAX_SMALL_FILE: u64 = 4096;

/// O que o `HEAD` diz.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Head {
    Branch(String),
    /// Commit avulso (sem branch): os 7 primeiros caracteres.
    Detached(String),
    Unknown,
}

/// Um projeto Git encontrado.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Repo {
    /// A pasta do projeto (a que tem o `.git`).
    pub root: PathBuf,
    /// Nome da pasta do projeto.
    pub name: String,
    pub head: Head,
}

impl Repo {
    /// Texto do branch para mostrar ("main", "a1b2c3d" ou vazio).
    pub fn head_label(&self) -> &str {
        match &self.head {
            Head::Branch(name) | Head::Detached(name) => name,
            Head::Unknown => "",
        }
    }
}

/// O caminho está numa pasta de servidor vista pelo FUSE do GVfs
/// (/run/user/…/gvfs/…)? Cada pasta subida ali seria uma ida à rede.
pub fn on_gvfs(path: &Path, mounts: &[MountPoint]) -> bool {
    mounts.iter().any(|m| m.fstype.starts_with("fuse.gvfsd-fuse") && path.starts_with(&m.dir))
}

/// Procura o projeto Git de `dir` subindo as pastas, sem passar para outro
/// disco (como o Git faz). Lê só arquivos pequenos; mesmo assim é chamada
/// fora da interface.
pub fn find_repo(dir: &Path) -> Option<Repo> {
    if !dir.is_absolute() {
        return None;
    }
    let device = std::fs::metadata(dir).ok()?.dev();
    let mut current = Some(dir);
    for _ in 0..MAX_DEPTH {
        let d = current?;
        if std::fs::metadata(d).ok()?.dev() != device {
            return None;
        }
        if let Some(repo) = repo_at(d) {
            return Some(repo);
        }
        current = d.parent();
    }
    None
}

/// `dir` tem um `.git` válido (pasta, ou arquivo de worktree/submódulo)?
fn repo_at(dir: &Path) -> Option<Repo> {
    let dotgit = dir.join(".git");
    let meta = std::fs::metadata(&dotgit).ok()?;
    let git_dir = if meta.is_dir() {
        dotgit
    } else if meta.is_file() {
        let target = parse_gitfile(&read_small(&dotgit)?)?;
        if target.is_absolute() { target } else { dir.join(target) }
    } else {
        return None;
    };
    if !looks_like_git_dir(&git_dir) {
        return None;
    }
    let head = read_small(&git_dir.join("HEAD")).map(|t| parse_head(&t)).unwrap_or(Head::Unknown);
    let name = dir
        .file_name()
        .map(|n| clean_text(&n.to_string_lossy(), MAX_NAME))
        .unwrap_or_else(|| "/".to_string());
    Some(Repo { root: dir.to_path_buf(), name, head })
}

/// Pasta com `HEAD` e objetos (ou, numa worktree, o `commondir` que leva a eles).
fn looks_like_git_dir(git_dir: &Path) -> bool {
    let is_file = |p: PathBuf| std::fs::metadata(p).map(|m| m.is_file()).unwrap_or(false);
    let is_dir = |p: PathBuf| std::fs::metadata(p).map(|m| m.is_dir()).unwrap_or(false);
    is_file(git_dir.join("HEAD")) && (is_dir(git_dir.join("objects")) || is_file(git_dir.join("commondir")))
}

/// Lê um arquivo comum pequeno, em UTF-8. Nada que não seja arquivo comum
/// (um FIFO travaria a leitura) e nada além de [`MAX_SMALL_FILE`].
fn read_small(path: &Path) -> Option<String> {
    if !std::fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)
        .ok()?;
    // Pode ter sido trocado entre a conferência e a abertura.
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_SMALL_FILE).read_to_end(&mut bytes).ok()?;
    String::from_utf8(bytes).ok()
}

/// Arquivo `.git` de uma worktree ou submódulo: "gitdir: <caminho>".
pub fn parse_gitfile(text: &str) -> Option<PathBuf> {
    let line = text.lines().next()?;
    let target = line.strip_prefix("gitdir:")?.trim();
    (!target.is_empty() && !target.contains('\0')).then(|| PathBuf::from(target))
}

/// Conteúdo do `HEAD`: "ref: refs/heads/main" ou o id de um commit.
pub fn parse_head(text: &str) -> Head {
    let line = text.lines().next().unwrap_or("").trim();
    if let Some(target) = line.strip_prefix("ref:") {
        return match target.trim().strip_prefix("refs/heads/") {
            Some(name) if valid_ref_name(name) => Head::Branch(name.to_string()),
            _ => Head::Unknown,
        };
    }
    if (line.len() == 40 || line.len() == 64) && line.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Head::Detached(line[..7].to_ascii_lowercase());
    }
    Head::Unknown
}

/// Nome de branch que dá para mostrar: sem controles, tamanho razoável.
fn valid_ref_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= MAX_NAME && !name.chars().any(|c| c.is_control())
}

/// Texto para mostrar: controles viram espaço e o tamanho é limitado.
pub fn clean_text(text: &str, max_chars: usize) -> String {
    let mut out: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).take(max_chars).collect();
    if text.chars().count() > max_chars {
        out.push('…');
    }
    out
}

/// Mensagem de commit para mostrar numa dica: as quebras de linha ficam
/// (sem `\r`), os outros controles viram espaço, sem linhas em branco no
/// fim, até [`MAX_MESSAGE_LINES`] linhas e [`MAX_MESSAGE`] caracteres.
pub fn clean_message(text: &str) -> String {
    clean_message_within(text, MAX_MESSAGE, MAX_MESSAGE_LINES)
}

/// [`clean_message`] com outros limites (o histórico usa menores).
pub fn clean_message_within(text: &str, max_chars: usize, max_lines: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let keep = lines.len().min(max_lines);
    let mut out = String::new();
    let mut chars = 0;
    let mut cut = keep < lines.len();
    'lines: for (i, line) in lines[..keep].iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        for c in line.chars() {
            if chars == max_chars {
                cut = true;
                break 'lines;
            }
            out.push(if c.is_control() { ' ' } else { c });
            chars += 1;
        }
    }
    let trimmed = out.trim_end().len();
    out.truncate(trimmed);
    if cut {
        out.push('…');
    }
    out
}

// ----------------------------------------------------------------------
// Texto simples entre o filho e o principal
// ----------------------------------------------------------------------

/// Codifica bytes numa linha de texto sem perda: o que é UTF-8 comum fica
/// igual; `\`, controles (inclusive a quebra de linha) e bytes que não são
/// UTF-8 viram `\xNN`.
pub fn escape(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    let hex = |out: &mut String, b: u8| out.push_str(&format!("\\x{b:02x}"));
    for chunk in bytes.utf8_chunks() {
        for c in chunk.valid().chars() {
            if c == '\\' || c.is_control() {
                let mut buf = [0u8; 4];
                for &b in c.encode_utf8(&mut buf).as_bytes() {
                    hex(&mut out, b);
                }
            } else {
                out.push(c);
            }
        }
        for &b in chunk.invalid() {
            hex(&mut out, b);
        }
    }
    out
}

/// O contrário de [`escape`]. Recusa `\` solto, controles e `\x` malformado.
pub fn unescape(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if chars.next()? != 'x' {
                return None;
            }
            let hi = chars.next()?.to_digit(16)?;
            let lo = chars.next()?.to_digit(16)?;
            out.push((hi * 16 + lo) as u8);
        } else if c.is_control() {
            return None;
        } else {
            let mut buf = [0u8; 4];
            out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
        }
    }
    Some(out)
}

/// Caminho de dentro do projeto: relativo, só com partes normais (nada de
/// "..", "." ou "/" no começo) e escrito do jeito simples. Uma pasta não
/// rastreada vem com "/" no fim.
pub fn safe_relative(rel: &Path) -> bool {
    let bytes = rel.as_os_str().as_bytes();
    let bytes = bytes.strip_suffix(b"/").unwrap_or(bytes);
    if bytes.is_empty() || bytes.contains(&0) {
        return false;
    }
    let rel = Path::new(OsStr::from_bytes(bytes));
    let plain: PathBuf = rel.components().collect();
    rel.components().all(|c| matches!(c, Component::Normal(_))) && plain.as_os_str() == rel.as_os_str()
}

// ----------------------------------------------------------------------
// Processo filho (libgit2)
// ----------------------------------------------------------------------

/// Por que o filho não leu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChildError {
    /// O repositório é de outro usuário (a libgit2 recusa, como o Git).
    Owner,
    /// Não abriu: danificado, incompleto ou com recurso desconhecido.
    Unreadable,
    /// Arrumação incomum (`core.worktree` apontando para outro lugar,
    /// repositório sem pasta de trabalho): não é lido.
    Unusual,
    /// head-file: o arquivo não está no último commit (ou não há commits).
    NotInHead,
    /// head-file: maior que [`MAX_FILE_BYTES`].
    TooBig,
    /// head-file: não é texto.
    Binary,
    /// head-file: no commit, não é um arquivo comum (atalho, submódulo, pasta).
    NotAFile,
    /// index-file: o arquivo não está na versão preparada.
    NotInIndex,
    Failed,
}

impl ChildError {
    pub fn code(self) -> i32 {
        match self {
            ChildError::Owner => 20,
            ChildError::Unreadable => 21,
            ChildError::Unusual => 22,
            ChildError::NotInHead => 23,
            ChildError::TooBig => 24,
            ChildError::Binary => 25,
            ChildError::NotAFile => 26,
            ChildError::NotInIndex => 27,
            ChildError::Failed => 1,
        }
    }

    pub fn from_code(code: i32) -> Self {
        match code {
            20 => ChildError::Owner,
            21 => ChildError::Unreadable,
            22 => ChildError::Unusual,
            23 => ChildError::NotInHead,
            24 => ChildError::TooBig,
            25 => ChildError::Binary,
            26 => ChildError::NotAFile,
            27 => ChildError::NotInIndex,
            _ => ChildError::Failed,
        }
    }
}

/// Chamado no começo de `main`: se o programa foi aberto como processo
/// filho de leitura do Git, lê, escreve o resultado e devolve o código de saída.
pub fn child_main_if_requested() -> Option<i32> {
    let mut args = std::env::args_os();
    if args.nth(1).as_deref() != Some(OsStr::new(CHILD_FLAG)) {
        return None;
    }
    // O Colunas fechou: o filho vai junto.
    // SAFETY: prctl e getppid só mexem neste processo.
    unsafe {
        libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
        if libc::getppid() == 1 {
            return Some(ChildError::Failed.code());
        }
    }
    let (Some(part), Some(root)) = (args.next(), args.next().map(PathBuf::from)) else { return Some(1) };
    let extra = args.next().map(PathBuf::from);
    crate::svg_preview::limit_child_resources(CHILD_MEMORY_BYTES, CHILD_CPU_SECONDS);
    let result = match (part.to_str(), extra) {
        (Some(PART_STATUS), None) => read_status(&root).map(String::into_bytes),
        (Some(PART_HEAD_FILE), Some(rel)) => read_head_file(&root, &rel),
        (Some(PART_INDEX_FILE), Some(rel)) => read_index_file(&root, &rel),
        (Some(PART_UPSTREAM), None) => read_upstream(&root).map(String::into_bytes),
        (Some(crate::git_lists::PART_BRANCHES), None) => crate::git_lists::read_branches(&root).map(String::into_bytes),
        (Some(crate::git_lists::PART_HISTORY), None) => crate::git_lists::read_history(&root).map(String::into_bytes),
        (Some(crate::git_lists::PART_REMOTES), None) => crate::git_lists::read_remotes(&root).map(String::into_bytes),
        _ => Err(ChildError::Failed),
    };
    Some(match result {
        Ok(bytes) => {
            let mut stdout = std::io::stdout().lock();
            match stdout.write_all(&bytes).and_then(|()| stdout.flush()) {
                Ok(()) => 0,
                Err(_) => 1,
            }
        }
        Err(e) => e.code(),
    })
}

/// Abre o repositório de `root` para ler, com a memória da libgit2 contida.
pub(crate) fn open(root: &Path) -> Result<git2::Repository, ChildError> {
    // SAFETY: só ajustes globais da libgit2, feitos antes de abrir qualquer
    // repositório, num processo de uma linha de execução só.
    unsafe {
        let _ = git2::opts::set_mwindow_size(32 * 1024 * 1024);
        let _ = git2::opts::set_mwindow_mapped_limit(512 * 1024 * 1024);
        let _ = git2::opts::set_mwindow_file_limit(128);
        let _ = git2::opts::set_cache_max_size(128 * 1024 * 1024);
    }
    // NO_SEARCH: exatamente esta pasta. Sem FROM_ENV: as variáveis GIT_*
    // do ambiente não mudam o que é aberto.
    let try_open = || {
        git2::Repository::open_ext(root, git2::RepositoryOpenFlags::NO_SEARCH, std::iter::empty::<&OsStr>())
    };
    let repo = match try_open() {
        Ok(repo) => repo,
        Err(e) if e.code() == git2::ErrorCode::Owner => return Err(ChildError::Owner),
        Err(_) => {
            // Uma pasta pessoal sem permissão de leitura impede a libgit2 de
            // abrir qualquer repositório. Tenta de novo sem a configuração
            // pessoal (~/.gitconfig, ~/.config/git).
            // SAFETY: ajuste global da libgit2, antes de abrir de novo.
            unsafe {
                let _ = git2::opts::set_search_path(git2::ConfigLevel::Global, "");
                let _ = git2::opts::set_search_path(git2::ConfigLevel::XDG, "");
            }
            try_open().map_err(|e| if e.code() == git2::ErrorCode::Owner { ChildError::Owner } else { ChildError::Unreadable })?
        }
    };
    // A pasta de trabalho tem que ser a do projeto (um `core.worktree` que
    // aponte para "/" faria a leitura varrer o disco inteiro).
    let workdir = repo.workdir().ok_or(ChildError::Unusual)?;
    let same = match (std::fs::canonicalize(workdir), std::fs::canonicalize(root)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };
    if !same {
        return Err(ChildError::Unusual);
    }
    Ok(repo)
}

/// Tipo de uma alteração, com a letra do `git status --short`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Conflicted,
    Added,
    Deleted,
    Modified,
    Untracked,
}

impl Change {
    pub fn letter(self) -> &'static str {
        match self {
            Change::Conflicted => "U",
            Change::Added => "A",
            Change::Deleted => "D",
            Change::Modified => "M",
            Change::Untracked => "?",
        }
    }

    fn from_letter(letter: &str) -> Option<Self> {
        Some(match letter {
            "U" => Change::Conflicted,
            "A" => Change::Added,
            "D" => Change::Deleted,
            "M" => Change::Modified,
            "?" => Change::Untracked,
            _ => return None,
        })
    }

}

/// Grupo de uma alteração, na ordem em que aparecem no painel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    Conflicted,
    /// Preparada para o próximo commit (no índice).
    Staged,
    /// Na pasta, ainda não preparada.
    Unstaged,
    Untracked,
}

impl Group {
    pub const ALL: [Group; 4] = [Group::Conflicted, Group::Staged, Group::Unstaged, Group::Untracked];

    fn id(self) -> &'static str {
        match self {
            Group::Conflicted => "c",
            Group::Staged => "s",
            Group::Unstaged => "w",
            Group::Untracked => "u",
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        Group::ALL.into_iter().find(|g| g.id() == id)
    }

    /// As letras que fazem sentido em cada grupo.
    fn allows(self, change: Change) -> bool {
        match self {
            Group::Conflicted => change == Change::Conflicted,
            Group::Staged => matches!(change, Change::Added | Change::Deleted | Change::Modified),
            Group::Unstaged => matches!(change, Change::Deleted | Change::Modified),
            Group::Untracked => change == Change::Untracked,
        }
    }

    pub fn index(self) -> usize {
        self as usize
    }
}

/// As linhas de um arquivo no painel, como no `git status`: com conflito,
/// só uma; senão a parte preparada e a da pasta (um arquivo preparado e
/// depois alterado aparece nas duas).
fn split_status(s: git2::Status) -> Vec<(Group, Change)> {
    use git2::Status as S;
    if s.contains(S::CONFLICTED) {
        return vec![(Group::Conflicted, Change::Conflicted)];
    }
    let mut out = Vec::new();
    if s.contains(S::INDEX_NEW) {
        out.push((Group::Staged, Change::Added));
    } else if s.contains(S::INDEX_DELETED) {
        out.push((Group::Staged, Change::Deleted));
    } else if s.intersects(S::INDEX_MODIFIED | S::INDEX_TYPECHANGE | S::INDEX_RENAMED) {
        out.push((Group::Staged, Change::Modified));
    }
    if s.contains(S::WT_NEW) {
        out.push((Group::Untracked, Change::Untracked));
    } else if s.contains(S::WT_DELETED) {
        out.push((Group::Unstaged, Change::Deleted));
    } else if s.intersects(S::WT_MODIFIED | S::WT_TYPECHANGE | S::WT_RENAMED) {
        out.push((Group::Unstaged, Change::Modified));
    }
    out
}

/// Lê branch, último commit e arquivos alterados, já no texto que vai para
/// o principal:
///
/// ```text
/// colunas-git-status 3
/// head branch <nome> | head detached <id> | head unborn <nome> | head unknown
/// state none | merge | revert | cherry-pick | bisect | rebase | am
/// commit <id> <resumo> | nocommit
/// author <nome do autor>               (estas três só depois de "commit")
/// time <data do autor, segundos desde 1970>
/// message <mensagem inteira>
/// total <quantos arquivos alterados>
/// counts <com conflito> <preparadas> <não preparadas> <não rastreadas>
/// e <grupo c|s|w|u> <letra> <caminho>   (até MAX_ENTRIES linhas, na ordem dos grupos)
/// end
/// ```
pub(crate) fn read_status(root: &Path) -> Result<String, ChildError> {
    let repo = open(root)?;
    let mut out = String::new();
    out.push_str(STATUS_MAGIC);
    out.push('\n');

    match repo.head() {
        Ok(head) if repo.head_detached().unwrap_or(false) => match head.target() {
            Some(id) => out.push_str(&format!("head detached {id}\n")),
            None => out.push_str("head unknown\n"),
        },
        Ok(head) if head.is_branch() => out.push_str(&format!("head branch {}\n", escape(head.shorthand_bytes()))),
        Ok(_) => out.push_str("head unknown\n"),
        Err(e) if e.code() == git2::ErrorCode::UnbornBranch => {
            let name = repo
                .find_reference("HEAD")
                .ok()
                .and_then(|r| r.symbolic_target_bytes().map(|t| t.to_vec()))
                .and_then(|t| t.strip_prefix(b"refs/heads/").map(|n| n.to_vec()));
            match name {
                Some(n) if !n.is_empty() => out.push_str(&format!("head unborn {}\n", escape(&n))),
                _ => out.push_str("head unknown\n"),
            }
        }
        Err(_) => out.push_str("head unknown\n"),
    }

    let state = InProgress::from_state(repo.state()).map_or("none", InProgress::id);
    out.push_str(&format!("state {state}\n"));

    match repo.head().ok().and_then(|h| h.peel_to_commit().ok()) {
        Some(commit) => {
            let summary = commit.summary_bytes().unwrap_or(b"");
            let summary = clean_text(&String::from_utf8_lossy(summary), MAX_SUMMARY);
            out.push_str(&format!("commit {} {}\n", commit.id(), escape(summary.as_bytes())));
            // Do autor, como no `git log` (sem o e-mail).
            let author = commit.author();
            let name = clean_text(&String::from_utf8_lossy(author.name_bytes()), MAX_AUTHOR);
            out.push_str(&format!("author {}\n", escape(name.as_bytes())));
            out.push_str(&format!("time {}\n", author.when().seconds()));
            let message = clean_message(&String::from_utf8_lossy(commit.message_bytes()));
            out.push_str(&format!("message {}\n", escape(message.as_bytes())));
        }
        None => out.push_str("nocommit\n"),
    }

    let mut opts = git2::StatusOptions::new();
    opts.include_untracked(true)
        // Pasta nova conta como um item (como o `git status`), sem descer.
        .recurse_untracked_dirs(false)
        .include_ignored(false)
        .include_unmodified(false)
        // Submódulos seriam outros repositórios para abrir.
        .exclude_submodules(true)
        .renames_head_to_index(false)
        .renames_index_to_workdir(false)
        // Só ler: o índice não é regravado.
        .update_index(false);
    let statuses = repo.statuses(Some(&mut opts)).map_err(|_| ChildError::Unreadable)?;
    let total = statuses.iter().filter(|e| !split_status(e.status()).is_empty()).count();
    let mut counts = [0u64; 4];
    let mut lines = String::new();
    let mut listed = 0usize;
    // Uma passada por grupo, na ordem do painel: os com conflito primeiro,
    // para nunca ficarem de fora da lista por causa do limite.
    for group in Group::ALL {
        for entry in statuses.iter() {
            for (g, change) in split_status(entry.status()) {
                if g != group {
                    continue;
                }
                counts[group.index()] += 1;
                let path = escape(entry.path_bytes());
                // Caminho enorme fica de fora da lista (mas conta no total).
                if listed < MAX_ENTRIES && !path.is_empty() && path.len() <= MAX_PATH_TEXT {
                    lines.push_str(&format!("e {} {} {path}\n", group.id(), change.letter()));
                    listed += 1;
                }
            }
        }
    }
    out.push_str(&format!("total {total}\ncounts {} {} {} {}\n", counts[0], counts[1], counts[2], counts[3]));
    out.push_str(&lines);
    out.push_str("end\n");
    Ok(out)
}

/// Caminho de arquivo que o principal pode pedir ao head-file: relativo,
/// só partes normais, sem "/" no fim.
pub fn valid_file_request(rel: &Path) -> bool {
    !rel.as_os_str().as_bytes().ends_with(b"/") && safe_relative(rel)
}

/// O conteúdo de `rel` no último commit, cru (sem filtros), depois da
/// primeira linha [`FILE_MAGIC`]. Só arquivo comum de texto, até
/// [`MAX_FILE_BYTES`].
pub(crate) fn read_head_file(root: &Path, rel: &Path) -> Result<Vec<u8>, ChildError> {
    if !valid_file_request(rel) {
        return Err(ChildError::Failed);
    }
    let repo = open(root)?;
    let tree = match repo.head() {
        Ok(head) => head.peel_to_tree().map_err(|_| ChildError::Unreadable)?,
        Err(e) if matches!(e.code(), git2::ErrorCode::UnbornBranch | git2::ErrorCode::NotFound) => {
            return Err(ChildError::NotInHead)
        }
        Err(_) => return Err(ChildError::Unreadable),
    };
    let entry = match tree.get_path(rel) {
        Ok(entry) => entry,
        Err(e) if e.code() == git2::ErrorCode::NotFound => return Err(ChildError::NotInHead),
        Err(_) => return Err(ChildError::Unreadable),
    };
    if entry.kind() != Some(git2::ObjectType::Blob) {
        return Err(ChildError::NotAFile);
    }
    file_output(&repo, entry.id(), entry.filemode() as u32)
}

/// O conteúdo de `rel` na versão preparada (o índice), no mesmo formato do
/// head-file.
pub(crate) fn read_index_file(root: &Path, rel: &Path) -> Result<Vec<u8>, ChildError> {
    if !valid_file_request(rel) {
        return Err(ChildError::Failed);
    }
    let repo = open(root)?;
    // Só ler: o índice não é regravado.
    let index = repo.index().map_err(|_| ChildError::Unreadable)?;
    // Estágio 0: a versão preparada (com conflito, não há).
    let entry = index.get_path(rel, 0).ok_or(ChildError::NotInIndex)?;
    file_output(&repo, entry.id, entry.mode)
}

/// O conteúdo do objeto `id`, depois da primeira linha [`FILE_MAGIC`]. Só
/// arquivo comum (modo 100644 ou 100755: nada de atalho, submódulo ou
/// pasta), de texto, até [`MAX_FILE_BYTES`].
fn file_output(repo: &git2::Repository, id: git2::Oid, mode: u32) -> Result<Vec<u8>, ChildError> {
    if mode != 0o100644 && mode != 0o100755 {
        return Err(ChildError::NotAFile);
    }
    // Tamanho antes de ler o conteúdo inteiro.
    let odb = repo.odb().map_err(|_| ChildError::Unreadable)?;
    let (size, kind) = odb.read_header(id).map_err(|_| ChildError::Unreadable)?;
    if kind != git2::ObjectType::Blob {
        return Err(ChildError::NotAFile);
    }
    if size as u64 > MAX_FILE_BYTES {
        return Err(ChildError::TooBig);
    }
    let blob = repo.find_blob(id).map_err(|_| ChildError::Unreadable)?;
    let content = blob.content();
    if content.len() as u64 > MAX_FILE_BYTES {
        return Err(ChildError::TooBig);
    }
    if content.iter().take(BINARY_PROBE).any(|&b| b == 0) {
        return Err(ChildError::Binary);
    }
    let mut out = Vec::with_capacity(FILE_MAGIC.len() + content.len());
    out.extend_from_slice(FILE_MAGIC);
    out.extend_from_slice(content);
    Ok(out)
}

/// Lê o branch de origem do branch atual, já no texto que vai para o
/// principal. Só o nome (nunca a URL do servidor); nada de rede: conta com
/// o que a última busca trouxe.
///
/// ```text
/// colunas-git-upstream 1
/// upstream none | upstream gone <nome> | upstream ok <à frente> <atrás> <nome>
/// fetched none | fetched <segundos desde 1970>
/// end
/// ```
pub(crate) fn read_upstream(root: &Path) -> Result<String, ChildError> {
    let repo = open(root)?;
    let mut out = format!("{UPSTREAM_MAGIC}\n");
    out.push_str(&upstream_line(&repo));
    // A última busca: quando o FETCH_HEAD foi gravado (fica na pasta comum,
    // também para worktrees). Sem seguir atalho nem abrir o arquivo.
    let fetched = std::fs::symlink_metadata(repo.commondir().join("FETCH_HEAD"))
        .ok()
        .filter(|m| m.file_type().is_file())
        .map(|m| m.mtime());
    match fetched {
        Some(t) => out.push_str(&format!("fetched {t}\n")),
        None => out.push_str("fetched none\n"),
    }
    out.push_str("end\n");
    Ok(out)
}

/// A linha `upstream …` (ver [`read_upstream`]).
fn upstream_line(repo: &git2::Repository) -> String {
    let none = "upstream none\n".to_string();
    let Ok(head) = repo.head() else { return none };
    if !head.is_branch() {
        return none;
    }
    let (Ok(local_name), Some(local_id)) = (head.name(), head.target()) else { return none };
    // Da configuração do branch (branch.<nome>.merge e o remoto): só o nome.
    let Ok(upstream) = repo.branch_upstream_name(local_name) else { return none };
    let full = upstream.as_ref();
    let short = full
        .strip_prefix(b"refs/remotes/")
        .or_else(|| full.strip_prefix(b"refs/heads/"))
        .unwrap_or(full);
    let name = escape(clean_text(&String::from_utf8_lossy(short), MAX_NAME).as_bytes());
    let Some(target) = upstream.as_str().ok().and_then(|n| repo.find_reference(n).ok()).and_then(|r| r.target()) else {
        return format!("upstream gone {name}\n");
    };
    match repo.graph_ahead_behind(local_id, target) {
        Ok((ahead, behind)) => format!("upstream ok {ahead} {behind} {name}\n"),
        Err(_) => format!("upstream gone {name}\n"),
    }
}

/// Confere o que o head-file mandou: a primeira linha, o tamanho e que é
/// texto. Devolve o conteúdo.
pub fn decode_file(data: &[u8]) -> Option<&[u8]> {
    let content = data.strip_prefix(FILE_MAGIC)?;
    if content.len() as u64 > MAX_FILE_BYTES || content.iter().take(BINARY_PROBE).any(|&b| b == 0) {
        return None;
    }
    Some(content)
}

// ----------------------------------------------------------------------
// Lado do Colunas: o que veio do filho, conferido
// ----------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HeadState {
    Branch(String),
    /// HEAD solto: o id inteiro do commit.
    Detached(String),
    /// Branch ainda sem commits (repositório recém-criado).
    Unborn(String),
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LastCommit {
    /// Id inteiro (40 ou 64 caracteres hexadecimais).
    pub id: String,
    pub summary: String,
    /// Nome do autor (pode ser vazio).
    pub author: String,
    /// Data do autor, em segundos desde 1970.
    pub time: i64,
    /// Mensagem inteira (com quebras de linha).
    pub message: String,
}

impl LastCommit {
    pub fn short_id(&self) -> &str {
        &self.id[..7]
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub group: Group,
    pub change: Change,
    /// Caminho exato dentro do projeto (bytes como no disco).
    pub path: PathBuf,
}

impl Entry {
    /// Caminho para mostrar.
    pub fn display(&self) -> String {
        clean_text(&self.path.to_string_lossy(), MAX_PATH_TEXT)
    }
}

/// Operação do Git que ficou no meio (o repositório não está "limpo").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InProgress {
    Merge,
    Revert,
    CherryPick,
    Bisect,
    Rebase,
    /// Aplicação de patches (`git am`).
    Am,
}

impl InProgress {
    fn from_state(state: git2::RepositoryState) -> Option<Self> {
        use git2::RepositoryState as S;
        Some(match state {
            S::Clean => return None,
            S::Merge => InProgress::Merge,
            S::Revert | S::RevertSequence => InProgress::Revert,
            S::CherryPick | S::CherryPickSequence => InProgress::CherryPick,
            S::Bisect => InProgress::Bisect,
            S::Rebase | S::RebaseInteractive | S::RebaseMerge => InProgress::Rebase,
            S::ApplyMailbox | S::ApplyMailboxOrRebase => InProgress::Am,
        })
    }

    fn id(self) -> &'static str {
        match self {
            InProgress::Merge => "merge",
            InProgress::Revert => "revert",
            InProgress::CherryPick => "cherry-pick",
            InProgress::Bisect => "bisect",
            InProgress::Rebase => "rebase",
            InProgress::Am => "am",
        }
    }

    fn from_id(id: &str) -> Option<Option<Self>> {
        Some(match id {
            "none" => None,
            "merge" => Some(InProgress::Merge),
            "revert" => Some(InProgress::Revert),
            "cherry-pick" => Some(InProgress::CherryPick),
            "bisect" => Some(InProgress::Bisect),
            "rebase" => Some(InProgress::Rebase),
            "am" => Some(InProgress::Am),
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    pub head: HeadState,
    /// Operação que ficou no meio, se houver.
    pub in_progress: Option<InProgress>,
    pub commit: Option<LastCommit>,
    /// Quantos arquivos alterados há (pode ser mais que `entries`).
    pub total: u64,
    /// Quantas linhas há em cada grupo (na ordem de [`Group::ALL`]); pode ser
    /// mais que as que estão em `entries`.
    pub counts: [u64; 4],
    /// As linhas, na ordem dos grupos.
    pub entries: Vec<Entry>,
}

impl Status {
    pub fn conflicts(&self) -> u64 {
        self.counts[Group::Conflicted.index()]
    }

    /// Quantas linhas há em todos os grupos.
    pub fn lines(&self) -> u64 {
        self.counts.iter().sum()
    }
}

pub(crate) fn hex_id(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Nome vindo do filho: codificado, sem controles, de tamanho razoável.
pub(crate) fn decode_name(text: &str) -> Option<String> {
    let bytes = unescape(text)?;
    let name = String::from_utf8_lossy(&bytes);
    valid_ref_name(&name).then(|| name.into_owned())
}

/// O branch de origem do branch atual.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Tracking {
    /// Sem branch de origem (ou fora de um branch).
    None,
    /// Configurado, mas não existe (apagado no servidor ou nunca buscado).
    Gone(String),
    /// Quantos commits só aqui (à frente) e só lá (atrás).
    Ok { name: String, ahead: u64, behind: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Upstream {
    pub tracking: Tracking,
    /// Quando foi a última busca no servidor (segundos desde 1970).
    pub fetched: Option<i64>,
}

/// Confere o que o upstream mandou. Qualquer coisa fora do formato recusa
/// tudo.
pub fn decode_upstream(data: &[u8]) -> Option<Upstream> {
    if data.len() > MAX_UPSTREAM_OUTPUT {
        return None;
    }
    let text = std::str::from_utf8(data).ok()?;
    let mut lines = text.strip_suffix('\n')?.split('\n');
    if lines.next()? != UPSTREAM_MAGIC {
        return None;
    }
    let tracking = match lines.next()?.strip_prefix("upstream ")? {
        "none" => Tracking::None,
        rest => match rest.split_once(' ')? {
            ("gone", name) => Tracking::Gone(decode_name(name)?),
            ("ok", rest) => {
                let (ahead, rest) = rest.split_once(' ')?;
                let (behind, name) = rest.split_once(' ')?;
                let count = |n: &str| n.bytes().all(|b| b.is_ascii_digit()).then(|| n.parse::<u64>().ok()).flatten();
                Tracking::Ok { name: decode_name(name)?, ahead: count(ahead)?, behind: count(behind)? }
            }
            _ => return None,
        },
    };
    let fetched = match lines.next()?.strip_prefix("fetched ")? {
        "none" => None,
        t => Some(t.parse::<i64>().ok()?),
    };
    if lines.next()? != "end" || lines.next().is_some() {
        return None;
    }
    Some(Upstream { tracking, fetched })
}

/// Confere, linha a linha, o que veio do filho. Qualquer coisa fora do
/// formato (ou do tamanho) recusa tudo.
pub fn decode_status(data: &[u8]) -> Option<Status> {
    if data.len() > MAX_OUTPUT {
        return None;
    }
    let text = std::str::from_utf8(data).ok()?;
    let body = text.strip_suffix('\n')?;
    let mut lines = body.split('\n');
    if lines.next()? != STATUS_MAGIC {
        return None;
    }
    let head = match lines.next()?.strip_prefix("head ")? {
        "unknown" => HeadState::Unknown,
        rest => match rest.split_once(' ')? {
            ("branch", name) => HeadState::Branch(decode_name(name)?),
            ("unborn", name) => HeadState::Unborn(decode_name(name)?),
            ("detached", id) if hex_id(id) => HeadState::Detached(id.to_ascii_lowercase()),
            _ => return None,
        },
    };
    let in_progress = InProgress::from_id(lines.next()?.strip_prefix("state ")?)?;
    let commit = match lines.next()? {
        "nocommit" => None,
        line => {
            let (id, summary) = line.strip_prefix("commit ")?.split_once(' ')?;
            if !hex_id(id) || summary.len() > MAX_SUMMARY * 4 * 4 {
                return None;
            }
            let summary = clean_text(&String::from_utf8_lossy(&unescape(summary)?), MAX_SUMMARY);
            // Cada caractere vira até 4 bytes, e cada byte até 4 ("\xNN").
            let author = lines.next()?.strip_prefix("author ")?;
            if author.len() > MAX_AUTHOR * 4 * 4 + 16 {
                return None;
            }
            let author = clean_text(&String::from_utf8_lossy(&unescape(author)?), MAX_AUTHOR);
            let time: i64 = lines.next()?.strip_prefix("time ")?.parse().ok()?;
            let message = lines.next()?.strip_prefix("message ")?;
            if message.len() > (MAX_MESSAGE + MAX_MESSAGE_LINES) * 4 * 4 + 16 {
                return None;
            }
            let message = clean_message(&String::from_utf8_lossy(&unescape(message)?));
            Some(LastCommit { id: id.to_ascii_lowercase(), summary, author, time, message })
        }
    };
    let total: u64 = lines.next()?.strip_prefix("total ")?.parse().ok()?;
    let mut counts = [0u64; 4];
    let mut fields = lines.next()?.strip_prefix("counts ")?.split(' ');
    for c in counts.iter_mut() {
        *c = fields.next()?.parse().ok()?;
    }
    if fields.next().is_some() || counts.iter().any(|&c| c > total) {
        return None;
    }
    let mut entries: Vec<Entry> = Vec::new();
    loop {
        let line = lines.next()?;
        if line == "end" {
            break;
        }
        let (group, rest) = line.strip_prefix("e ")?.split_once(' ')?;
        let (letter, path) = rest.split_once(' ')?;
        if entries.len() >= MAX_ENTRIES || path.len() > MAX_PATH_TEXT {
            return None;
        }
        let group = Group::from_id(group)?;
        let change = Change::from_letter(letter)?;
        // Cada letra no seu grupo, e os grupos na ordem.
        if !group.allows(change) || entries.last().is_some_and(|e| e.group > group) {
            return None;
        }
        let path = PathBuf::from(std::ffi::OsString::from(OsStr::from_bytes(&unescape(path)?)));
        if !safe_relative(&path) {
            return None;
        }
        entries.push(Entry { group, change, path });
    }
    let listed_beyond_count =
        Group::ALL.iter().any(|g| entries.iter().filter(|e| e.group == *g).count() as u64 > counts[g.index()]);
    if lines.next().is_some() || listed_beyond_count || total > counts.iter().sum::<u64>() {
        return None;
    }
    Some(Status { head, in_progress, commit, total, counts, entries })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("colunas-git-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Um `.git` mínimo feito à mão (sem o programa git).
    fn fake_repo(root: &Path, head: &str) {
        fs::create_dir_all(root.join(".git/objects")).unwrap();
        fs::write(root.join(".git/HEAD"), head).unwrap();
    }

    fn mkfifo(path: &Path) {
        let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: cria um FIFO no caminho dado.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    }

    #[test]
    fn head_branch_solto_e_estranho() {
        assert_eq!(parse_head("ref: refs/heads/main\n"), Head::Branch("main".into()));
        assert_eq!(parse_head("ref:refs/heads/feat/x"), Head::Branch("feat/x".into()));
        let id = "A1B2C3D4E5F60718293a4b5c6d7e8f9012345678";
        assert_eq!(parse_head(id), Head::Detached("a1b2c3d".into()));
        assert_eq!(parse_head(&"f".repeat(64)), Head::Detached("fffffff".into()));
        assert_eq!(parse_head("ref: refs/remotes/origin/main"), Head::Unknown);
        assert_eq!(parse_head("ref: refs/heads/"), Head::Unknown);
        assert_eq!(parse_head("ref: refs/heads/a\u{1b}[31mb"), Head::Unknown);
        assert_eq!(parse_head(&format!("ref: refs/heads/{}", "x".repeat(300))), Head::Unknown);
        assert_eq!(parse_head("1234"), Head::Unknown);
        assert_eq!(parse_head(&"g".repeat(40)), Head::Unknown);
        assert_eq!(parse_head(""), Head::Unknown);
    }

    #[test]
    fn arquivo_gitfile() {
        assert_eq!(parse_gitfile("gitdir: /a/b/.git/worktrees/x\n"), Some(PathBuf::from("/a/b/.git/worktrees/x")));
        assert_eq!(parse_gitfile("gitdir: ../.git/modules/m"), Some(PathBuf::from("../.git/modules/m")));
        assert_eq!(parse_gitfile("gitdir:   "), None);
        assert_eq!(parse_gitfile("gitdir: a\0b"), None);
        assert_eq!(parse_gitfile("outra coisa"), None);
        assert_eq!(parse_gitfile(""), None);
    }

    #[test]
    fn texto_limpo() {
        assert_eq!(clean_text("a\nb\tc", 10), "a b c");
        assert_eq!(clean_text("abcdef", 3), "abc…");
    }

    #[test]
    fn mensagem_limpa() {
        assert_eq!(clean_message("Título\r\n\r\nCorpo\tcom\x1b[0m cor\n\n\n"), "Título\n\nCorpo com [0m cor");
        assert_eq!(clean_message(""), "");
        let many: String = (0..100).map(|i| format!("linha {i}\n")).collect();
        let cut = clean_message(&many);
        assert_eq!(cut.lines().count(), MAX_MESSAGE_LINES);
        assert!(cut.ends_with('…'));
        let long = clean_message(&"x".repeat(MAX_MESSAGE * 3));
        assert_eq!(long.chars().count(), MAX_MESSAGE + 1);
        assert!(long.ends_with('…'));
    }

    #[test]
    fn acha_subindo_as_pastas() {
        let base = temp("acha");
        let root = base.join("projeto");
        fake_repo(&root, "ref: refs/heads/main\n");
        fs::create_dir_all(root.join("src/fundo")).unwrap();
        let repo = find_repo(&root.join("src/fundo")).unwrap();
        assert_eq!(repo.root, root);
        assert_eq!(repo.name, "projeto");
        assert_eq!(repo.head_label(), "main");
        assert_eq!(find_repo(&base), None);
        assert_eq!(find_repo(Path::new("relativo")), None);
        assert_eq!(find_repo(&base.join("nao-existe")), None);
        let _ = fs::remove_dir_all(&base);
    }

    /// `git init` sem commits: o HEAD já aponta para o branch.
    #[test]
    fn repositorio_vazio() {
        let base = temp("vazio");
        fake_repo(&base, "ref: refs/heads/trunk\n");
        assert_eq!(find_repo(&base).unwrap().head, Head::Branch("trunk".into()));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn worktree_por_arquivo() {
        let base = temp("worktree");
        let main = base.join("principal");
        fake_repo(&main, "ref: refs/heads/main\n");
        let wt_git = main.join(".git/worktrees/outro");
        fs::create_dir_all(&wt_git).unwrap();
        fs::write(wt_git.join("HEAD"), "ref: refs/heads/feature\n").unwrap();
        fs::write(wt_git.join("commondir"), "../..\n").unwrap();
        let wt = base.join("outro");
        fs::create_dir_all(&wt).unwrap();
        fs::write(wt.join(".git"), format!("gitdir: {}\n", wt_git.display())).unwrap();
        let repo = find_repo(&wt).unwrap();
        assert_eq!(repo.root, wt);
        assert_eq!(repo.head_label(), "feature");
        // Caminho relativo, como nos submódulos.
        let sub = main.join("sub");
        fs::create_dir_all(main.join(".git/modules/sub/objects")).unwrap();
        fs::write(main.join(".git/modules/sub/HEAD"), "0123456789abcdef0123456789abcdef01234567\n").unwrap();
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join(".git"), "gitdir: ../.git/modules/sub\n").unwrap();
        assert_eq!(find_repo(&sub).unwrap().head, Head::Detached("0123456".into()));
        let _ = fs::remove_dir_all(&base);
    }

    /// Danificado: sem objetos, sem HEAD, HEAD ilegível, gitfile apontando
    /// para o nada. Nada disso é projeto (ou é, sem branch conhecido).
    #[test]
    fn repositorio_danificado() {
        let base = temp("danificado");
        let sem_objetos = base.join("a");
        fs::create_dir_all(sem_objetos.join(".git")).unwrap();
        fs::write(sem_objetos.join(".git/HEAD"), "ref: refs/heads/main").unwrap();
        assert_eq!(find_repo(&sem_objetos), None);

        let sem_head = base.join("b");
        fs::create_dir_all(sem_head.join(".git/objects")).unwrap();
        assert_eq!(find_repo(&sem_head), None);

        let lixo = base.join("c");
        fake_repo(&lixo, "");
        fs::write(lixo.join(".git/HEAD"), [0xff, 0xfe, 0x00, 0x01]).unwrap();
        assert_eq!(find_repo(&lixo).unwrap().head, Head::Unknown);

        let perdido = base.join("d");
        fs::create_dir_all(&perdido).unwrap();
        fs::write(perdido.join(".git"), "gitdir: /nao/existe/mesmo\n").unwrap();
        assert_eq!(find_repo(&perdido), None);
        fs::write(perdido.join(".git"), "isto não é um gitfile").unwrap();
        assert_eq!(find_repo(&perdido), None);
        let _ = fs::remove_dir_all(&base);
    }

    /// Hostil: FIFOs no lugar do `.git` e do HEAD (ler travaria), HEAD
    /// enorme, branch com controles de terminal, laço de atalhos.
    #[test]
    fn repositorio_hostil() {
        let base = temp("hostil");
        let fifo_dotgit = base.join("a");
        fs::create_dir_all(&fifo_dotgit).unwrap();
        mkfifo(&fifo_dotgit.join(".git"));
        let started = std::time::Instant::now();
        assert_eq!(find_repo(&fifo_dotgit), None);

        let fifo_head = base.join("b");
        fs::create_dir_all(fifo_head.join(".git/objects")).unwrap();
        mkfifo(&fifo_head.join(".git/HEAD"));
        assert_eq!(find_repo(&fifo_head), None, "HEAD que não é arquivo comum");

        let fifo_gitfile = base.join("c");
        fs::create_dir_all(&fifo_gitfile).unwrap();
        mkfifo(&base.join("c-fifo"));
        std::os::unix::fs::symlink(base.join("c-fifo"), fifo_gitfile.join(".git")).unwrap();
        assert_eq!(find_repo(&fifo_gitfile), None);
        assert!(started.elapsed() < std::time::Duration::from_secs(2), "nenhum FIFO foi lido");

        let enorme = base.join("d");
        fake_repo(&enorme, "");
        fs::write(enorme.join(".git/HEAD"), format!("ref: refs/heads/{}", "x".repeat(10 * 1024 * 1024))).unwrap();
        assert_eq!(find_repo(&enorme).unwrap().head, Head::Unknown);

        let controles = base.join("e");
        fake_repo(&controles, "ref: refs/heads/ok\u{7}\n");
        assert_eq!(find_repo(&controles).unwrap().head, Head::Unknown);

        let laco = base.join("f");
        fs::create_dir_all(&laco).unwrap();
        std::os::unix::fs::symlink(laco.join(".git"), laco.join(".git")).unwrap();
        assert_eq!(find_repo(&laco), None);

        // Nome de pasta com controles: mostrado sem eles.
        let feio = base.join("p\u{1b}[2Jq");
        fake_repo(&feio, "ref: refs/heads/main");
        assert_eq!(find_repo(&feio).unwrap().name, "p [2Jq");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn pastas_do_gvfs_ficam_de_fora() {
        let mounts = crate::location::parse_mounts(
            b"/dev/sda1 / ext4 rw 0 0\ngvfsd-fuse /run/user/1000/gvfs fuse.gvfsd-fuse rw 0 0\n",
        );
        assert!(on_gvfs(Path::new("/run/user/1000/gvfs/sftp:host=x/home"), &mounts));
        assert!(on_gvfs(Path::new("/run/user/1000/gvfs"), &mounts));
        assert!(!on_gvfs(Path::new("/run/user/1000/gvfsx"), &mounts));
        assert!(!on_gvfs(Path::new("/home/eu/projeto"), &mounts));
    }

    // ------------------------------------------------------------------
    // Formato entre o filho e o principal
    // ------------------------------------------------------------------

    #[test]
    fn codificar_sem_perda() {
        for bytes in [
            &b"simples.txt"[..],
            "acentuação/日本.md".as_bytes(),
            b"barra\\invertida",
            b"quebra\nde\rlinha\t",
            b"\x1b[31mvermelho",
            b"\xff\xfe nao utf8 \xc3",
            "\u{85}\u{7f}".as_bytes(),
            b"",
        ] {
            let text = escape(bytes);
            assert!(!text.chars().any(|c| c.is_control()), "{text:?}");
            assert_eq!(unescape(&text).as_deref(), Some(bytes), "{text:?}");
        }
        assert_eq!(escape("a b/ç".as_bytes()), "a b/ç");
        assert_eq!(unescape("\\"), None);
        assert_eq!(unescape("\\x4"), None);
        assert_eq!(unescape("\\y41"), None);
        assert_eq!(unescape("\\xzz"), None);
        assert_eq!(unescape("a\tb"), None);
    }

    #[test]
    fn caminho_relativo_seguro() {
        for ok in ["a", "a/b.txt", "pasta/", "ç/日本", "a..b", ".gitignore"] {
            assert!(safe_relative(Path::new(ok)), "{ok}");
        }
        for bad in ["", "/", "/etc/passwd", "..", "../x", "a/../b", "./a", "a/./b", "a//b", "a/b//"] {
            assert!(!safe_relative(Path::new(bad)), "{bad}");
        }
    }

    fn sample() -> String {
        format!(
            "{STATUS_MAGIC}\nhead branch main\nstate none\ncommit {} Primeiro\\x09commit\nauthor Maria\\x07 Silva\ntime 1700000000\nmessage Primeiro\\x09commit\\x0a\\x0acorpo \\x1b[31mvermelho\ntotal 3\ncounts 0 1 1 1\ne s A n\\xffo\ne w M src/a.rs\ne u ? nova/\nend\n",
            "a".repeat(40)
        )
    }

    #[test]
    fn saida_do_filho_conferida() {
        let st = decode_status(sample().as_bytes()).unwrap();
        assert_eq!(st.head, HeadState::Branch("main".into()));
        let commit = st.commit.unwrap();
        assert_eq!(commit.short_id(), "aaaaaaa");
        assert_eq!(commit.summary, "Primeiro commit");
        assert_eq!(commit.author, "Maria  Silva", "controle vira espaço");
        assert_eq!(commit.time, 1_700_000_000);
        assert_eq!(commit.message, "Primeiro commit\n\ncorpo  [31mvermelho", "quebras ficam, ESC não");
        assert_eq!(st.total, 3);
        assert_eq!(st.entries.len(), 3);
        assert_eq!(st.counts, [0, 1, 1, 1]);
        assert_eq!(st.entries[1], Entry { group: Group::Unstaged, change: Change::Modified, path: "src/a.rs".into() });
        assert_eq!((st.entries[2].group, st.entries[2].change), (Group::Untracked, Change::Untracked));
        assert_eq!((st.entries[0].group, st.entries[0].change), (Group::Staged, Change::Added));
        assert_eq!(st.entries[0].path.as_os_str().as_bytes(), b"n\xffo");
        assert_eq!(st.entries[0].display(), "n\u{fffd}o");

        let vazio = format!("{STATUS_MAGIC}\nhead unborn trunk\nstate none\nnocommit\ntotal 0\ncounts 0 0 0 0\nend\n");
        let st = decode_status(vazio.as_bytes()).unwrap();
        assert_eq!((st.head, st.commit, st.total), (HeadState::Unborn("trunk".into()), None, 0));
        let solto = format!("{STATUS_MAGIC}\nhead detached {}\nstate rebase\nnocommit\ntotal 0\ncounts 0 0 0 0\nend\n", "B".repeat(64));
        assert_eq!(decode_status(solto.as_bytes()).unwrap().head, HeadState::Detached("b".repeat(64)));
    }

    #[test]
    fn saida_fora_do_formato_e_recusada() {
        let good = sample();
        let bad = [
            good.replace(STATUS_MAGIC, "colunas-git-status 2"),
            good.replace("state none", "state rebasing"),
            good.replace("state none\n", ""),
            good.replace("counts 0 1 1 1", "counts 4 1 1 1"),
            good.replace("counts 0 1 1 1", "counts 0 1 0 1"),
            good.replace("counts 0 1 1 1", "counts 0 1 1"),
            good.replace("counts 0 1 1 1", "counts 0 1 1 1 1"),
            good.replace("counts 0 1 1 1", "counts 0 1 1 x"),
            good.replace("counts 0 1 1 1\n", ""),
            good.replace("e w M src/a.rs", "e w U src/a.rs"),
            good.replace("e w M src/a.rs", "e w A src/a.rs"),
            good.replace("e s A n", "e s ? n"),
            good.replace("e w M src/a.rs", "e x M src/a.rs"),
            good.replace("e w M src/a.rs\ne u ? nova/", "e u ? nova/\ne w M src/a.rs"),
            good.replace("head branch main", "head branch "),
            good.replace("head branch main", "head branch a\\x07b"),
            good.replace("head branch main", "head sideways x"),
            good.replace("head branch main", "head detached 1234"),
            good.replace(&format!("commit {}", "a".repeat(40)), "commit xyz"),
            good.replace("author Maria\\x07 Silva\n", ""),
            good.replace("author Maria", "autor Maria"),
            good.replace("author Maria", &format!("author {}", "\\xff".repeat(MAX_AUTHOR * 4 + 8))),
            good.replace("author Maria", "author Maria\\q"),
            good.replace("time 1700000000", "time x"),
            good.replace("time 1700000000", "time 1.5"),
            good.replace("time 1700000000", "time 99999999999999999999"),
            good.replace("time 1700000000\n", ""),
            good.replace("message Primeiro", &format!("message {}", "\\xff".repeat((MAX_MESSAGE + MAX_MESSAGE_LINES) * 4 + 8))),
            good.replace("message Primeiro", "mensagem Primeiro"),
            good.replace("total 3", "total 0"),
            good.replace("total 3", "total -1"),
            good.replace("e w M src/a.rs", "e w X src/a.rs"),
            good.replace("e w M src/a.rs", "e w M ../fora"),
            good.replace("e w M src/a.rs", "e w M /etc/passwd"),
            good.replace("e w M src/a.rs", "e w M a/./b"),
            good.replace("e w M src/a.rs", "e w M a\\x00b"),
            good.replace("e w M src/a.rs", "e w M "),
            good.replace("e w M src/a.rs", "e w M a\\q"),
            good.replace("end\n", "end\nmais\n"),
            good.replace("end\n", ""),
            good.replace("end\n", "end"),
            good.replace("e w M", "e w  M"),
            good.replace("src/a.rs", &"x".repeat(MAX_PATH_TEXT + 1)),
        ];
        for b in &bad {
            assert_eq!(decode_status(b.as_bytes()), None, "{b:?}");
        }
        let mut not_utf8 = good.into_bytes();
        not_utf8.insert(30, 0xff);
        assert_eq!(decode_status(&not_utf8), None);
        assert_eq!(decode_status(b""), None);
        assert_eq!(decode_status(&vec![b'a'; MAX_OUTPUT + 1]), None);

        // Mais itens que o limite: recusado.
        let mut many = format!("{STATUS_MAGIC}\nhead unknown\nstate none\nnocommit\ntotal 5000\ncounts 0 0 5000 0\n");
        for i in 0..=MAX_ENTRIES {
            many.push_str(&format!("e w M f{i}\n"));
        }
        many.push_str("end\n");
        assert_eq!(decode_status(many.as_bytes()), None);
    }

    // ------------------------------------------------------------------
    // Leitura (a mesma função que o filho roda), com repositórios de verdade
    // ------------------------------------------------------------------

    fn commit_all(repo: &git2::Repository, message: &str) {
        let mut index = repo.index().unwrap();
        index.add_all(["*"], git2::IndexAddOption::DEFAULT, None).unwrap();
        index.write().unwrap();
        let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
        let sig = git2::Signature::now("Teste", "teste@example.com").unwrap();
        let parent = repo.head().ok().and_then(|h| h.peel_to_commit().ok());
        let parents: Vec<&git2::Commit> = parent.iter().collect();
        repo.commit(Some("HEAD"), &sig, &sig, message, &tree, &parents).unwrap();
    }

    fn status_of(root: &Path) -> Result<Status, ChildError> {
        read_status(root).map(|text| decode_status(text.as_bytes()).expect("formato válido"))
    }

    #[test]
    fn le_branch_commit_e_alteracoes() {
        let base = temp("status");
        let repo = git2::Repository::init(&base).unwrap();
        fs::write(base.join("a.txt"), "um").unwrap();
        fs::write(base.join("b.txt"), "dois").unwrap();
        fs::write(base.join("sai.txt"), "tres").unwrap();
        commit_all(&repo, "Primeiro commit\n\ncorpo que não aparece");
        fs::write(base.join("a.txt"), "mudou").unwrap();
        fs::remove_file(base.join("sai.txt")).unwrap();
        fs::write(base.join("novo.txt"), "x").unwrap();
        fs::create_dir_all(base.join("pasta/funda")).unwrap();
        fs::write(base.join("pasta/funda/z"), "x").unwrap();
        fs::write(base.join("adicionado"), "x").unwrap();
        repo.index().unwrap().add_path(Path::new("adicionado")).unwrap();
        // O índice não é gravado (add_path só em memória): "adicionado"
        // aparece como não rastreado. Grava para virar "A".
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("adicionado")).unwrap();
        index.write().unwrap();
        let index_before = fs::read(base.join(".git/index")).unwrap();

        let st = status_of(&base).unwrap();
        let name = match &st.head {
            HeadState::Branch(n) => n.clone(),
            other => panic!("{other:?}"),
        };
        assert!(name == "master" || name == "main");
        let commit = st.commit.as_ref().unwrap();
        assert_eq!(commit.summary, "Primeiro commit");
        assert_eq!(commit.author, "Teste");
        assert_eq!(commit.message, "Primeiro commit\n\ncorpo que não aparece");
        assert!((commit.time - repo.head().unwrap().peel_to_commit().unwrap().author().when().seconds()).abs() == 0);
        let mut got: Vec<(Change, String)> = st.entries.iter().map(|e| (e.change, e.display())).collect();
        got.sort_by(|a, b| a.1.cmp(&b.1));
        assert_eq!(
            got,
            vec![
                (Change::Modified, "a.txt".into()),
                (Change::Added, "adicionado".into()),
                (Change::Untracked, "novo.txt".into()),
                (Change::Untracked, "pasta/".into()),
                (Change::Deleted, "sai.txt".into()),
            ]
        );
        assert_eq!(st.total, 5);
        assert_eq!(fs::read(base.join(".git/index")).unwrap(), index_before, "o índice não foi regravado");

        // HEAD solto.
        let id = repo.head().unwrap().target().unwrap();
        repo.set_head_detached(id).unwrap();
        assert_eq!(status_of(&base).unwrap().head, HeadState::Detached(id.to_string()));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn repositorio_vazio_de_verdade() {
        let base = temp("status-vazio");
        git2::Repository::init(&base).unwrap();
        let st = status_of(&base).unwrap();
        assert!(matches!(st.head, HeadState::Unborn(_)), "{:?}", st.head);
        assert_eq!((st.commit, st.total), (None, 0));
        fs::write(base.join("x"), "x").unwrap();
        assert_eq!(
            status_of(&base).unwrap().entries,
            vec![Entry { group: Group::Untracked, change: Change::Untracked, path: "x".into() }]
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn muitas_alteracoes_listam_so_o_limite() {
        let base = temp("status-muitas");
        git2::Repository::init(&base).unwrap();
        for i in 0..1500 {
            fs::write(base.join(format!("f{i:04}")), "x").unwrap();
        }
        let text = read_status(&base).unwrap();
        let st = decode_status(text.as_bytes()).unwrap();
        assert_eq!(st.total, 1500);
        assert_eq!(st.entries.len(), MAX_ENTRIES);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn nomes_estranhos_chegam_sem_perda() {
        let base = temp("status-nomes");
        git2::Repository::init(&base).unwrap();
        let weird = std::ffi::OsStr::from_bytes(b"linha\nquebrada \xff \\ \x1b[2J.txt");
        fs::write(base.join(weird), "x").unwrap();
        let st = status_of(&base).unwrap();
        assert_eq!(st.entries.len(), 1);
        assert_eq!(st.entries[0].path.as_os_str(), weird);
        assert!(!st.entries[0].display().chars().any(|c| c.is_control()));
        let _ = fs::remove_dir_all(&base);
    }

    /// Nada configurado no repositório é executado: fsmonitor, filtros
    /// clean/smudge/process, hooks. Cada um tentaria criar um arquivo.
    #[test]
    fn nada_do_repositorio_e_executado() {
        let base = temp("status-hostil");
        let root = base.join("p");
        let repo = git2::Repository::init(&root).unwrap();
        let marker = base.join("executou");
        let cmd = format!("touch {}", marker.display());
        {
            let mut cfg = repo.config().unwrap();
            cfg.set_str("core.fsmonitor", &cmd).unwrap();
            cfg.set_str("filter.mal.clean", &cmd).unwrap();
            cfg.set_str("filter.mal.smudge", &cmd).unwrap();
            cfg.set_str("filter.mal.process", &cmd).unwrap();
            cfg.set_bool("filter.mal.required", true).unwrap();
            cfg.set_str("diff.mal.textconv", &cmd).unwrap();
        }
        fs::write(root.join(".gitattributes"), "* filter=mal diff=mal\n").unwrap();
        for hook in ["pre-commit", "post-checkout", "post-index-change", "reference-transaction", "fsmonitor-watchman"] {
            let path = root.join(".git/hooks").join(hook);
            fs::write(&path, format!("#!/bin/sh\n{cmd}\n")).unwrap();
            std::os::unix::fs::PermissionsExt::set_mode(&mut fs::metadata(&path).unwrap().permissions(), 0o755);
            fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        }
        fs::write(root.join("a.txt"), "um").unwrap();
        commit_all(&repo, "um");
        fs::write(root.join("a.txt"), "dois").unwrap();
        let _ = fs::remove_file(&marker);
        let st = status_of(&root).unwrap();
        assert!(st.entries.iter().any(|e| e.path == Path::new("a.txt")));
        assert!(!marker.exists(), "algo do repositório foi executado");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn pasta_de_trabalho_em_outro_lugar_nao_e_lida() {
        let base = temp("status-worktree");
        let repo = git2::Repository::init(&base).unwrap();
        // "/" é de outro dono: a libgit2 já recusa.
        repo.config().unwrap().set_str("core.worktree", "/").unwrap();
        assert!(matches!(read_status(&base), Err(ChildError::Owner | ChildError::Unusual)));
        let elsewhere = base.join("outro-lugar");
        fs::create_dir_all(&elsewhere).unwrap();
        repo.config().unwrap().set_str("core.worktree", elsewhere.to_str().unwrap()).unwrap();
        assert_eq!(read_status(&base), Err(ChildError::Unusual));
        let bare = base.join("nu");
        git2::Repository::init_bare(&bare).unwrap();
        assert!(read_status(&bare).is_err());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn repositorio_danificado_de_verdade() {
        let base = temp("status-danificado");
        // Índice com lixo.
        let a = base.join("a");
        let repo = git2::Repository::init(&a).unwrap();
        fs::write(a.join("x"), "x").unwrap();
        commit_all(&repo, "um");
        fs::write(a.join(".git/index"), b"DIRC lixo lixo lixo").unwrap();
        assert!(read_status(&a).is_err());
        // Branch apontando para um commit que não existe.
        let b = base.join("b");
        git2::Repository::init(&b).unwrap();
        fs::create_dir_all(b.join(".git/refs/heads")).unwrap();
        fs::write(b.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(b.join(".git/refs/heads/main"), format!("{}\n", "1".repeat(40))).unwrap();
        match read_status(&b) {
            Ok(text) => assert_eq!(decode_status(text.as_bytes()).unwrap().commit, None),
            Err(e) => assert_eq!(e, ChildError::Unreadable),
        }
        // Objetos apagados.
        let c = base.join("c");
        let repo = git2::Repository::init(&c).unwrap();
        fs::write(c.join("x"), "x").unwrap();
        commit_all(&repo, "um");
        fs::remove_dir_all(c.join(".git/objects")).unwrap();
        fs::create_dir_all(c.join(".git/objects")).unwrap();
        let _ = read_status(&c);
        // Configuração ilegível.
        let d = base.join("d");
        git2::Repository::init(&d).unwrap();
        fs::write(d.join(".git/config"), "[core\n\u{0}\u{0}lixo = = =").unwrap();
        assert_eq!(read_status(&d), Err(ChildError::Unreadable));
        // Nem repositório é.
        assert_eq!(read_status(&base), Err(ChildError::Unreadable));
        let _ = fs::remove_dir_all(&base);
    }


    fn upstream_of(root: &Path) -> Upstream {
        decode_upstream(read_upstream(root).unwrap().as_bytes()).expect("formato válido")
    }

    /// Um commit fora do HEAD, filho de `parent` (o que o servidor teria).
    fn commit_elsewhere(repo: &git2::Repository, parent: git2::Oid, message: &str) -> git2::Oid {
        let parent = repo.find_commit(parent).unwrap();
        let sig = git2::Signature::now("Outro", "outro@example.com").unwrap();
        repo.commit(None, &sig, &sig, message, &parent.tree().unwrap(), &[&parent]).unwrap()
    }

    #[test]
    fn branch_de_origem() {
        let base = temp("upstream");
        let repo = git2::Repository::init(&base).unwrap();
        fs::write(base.join("a"), "a").unwrap();
        commit_all(&repo, "base");
        let branch = repo.head().unwrap().shorthand().unwrap().to_string();
        let base_id = repo.head().unwrap().target().unwrap();

        // Sem configuração: sem branch de origem.
        assert_eq!(upstream_of(&base), Upstream { tracking: Tracking::None, fetched: None });

        // Configurado à mão (como o `git clone` faz), com senha na URL.
        let mut cfg = fs::read_to_string(base.join(".git/config")).unwrap();
        cfg.push_str(&format!(
            "[remote \"origin\"]\n\turl = https://fulano:senha-secreta@servidor.example/x.git\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n[branch \"{branch}\"]\n\tremote = origin\n\tmerge = refs/heads/{branch}\n"
        ));
        fs::write(base.join(".git/config"), cfg).unwrap();
        let origin = format!("origin/{branch}");
        // Ainda não buscado: o ref não existe.
        assert_eq!(upstream_of(&base).tracking, Tracking::Gone(origin.clone()));

        // Servidor com 1 commit que não temos; aqui, 2 que ele não tem.
        let theirs = commit_elsewhere(&repo, base_id, "lá");
        repo.reference(&format!("refs/remotes/origin/{branch}"), theirs, true, "teste").unwrap();
        fs::write(base.join("a"), "b").unwrap();
        commit_all(&repo, "aqui 1");
        fs::write(base.join("a"), "c").unwrap();
        commit_all(&repo, "aqui 2");
        fs::write(base.join(".git/FETCH_HEAD"), "x").unwrap();
        let up = upstream_of(&base);
        assert_eq!(up.tracking, Tracking::Ok { name: origin.clone(), ahead: 2, behind: 1 });
        let fetched = up.fetched.expect("FETCH_HEAD existe");
        assert!((fetched - glib::real_time() / 1_000_000).abs() < 60);
        let raw = read_upstream(&base).unwrap();
        assert!(!raw.contains("senha") && !raw.contains("servidor.example") && !raw.contains("fulano"), "{raw}");

        // Em dia.
        let head = repo.head().unwrap().target().unwrap();
        repo.reference(&format!("refs/remotes/origin/{branch}"), head, true, "teste").unwrap();
        assert_eq!(upstream_of(&base).tracking, Tracking::Ok { name: origin.clone(), ahead: 0, behind: 0 });

        // FETCH_HEAD que não é arquivo comum: ignorado, sem abrir.
        fs::remove_file(base.join(".git/FETCH_HEAD")).unwrap();
        std::os::unix::fs::symlink("/etc/passwd", base.join(".git/FETCH_HEAD")).unwrap();
        assert_eq!(upstream_of(&base).fetched, None);
        fs::remove_file(base.join(".git/FETCH_HEAD")).unwrap();
        nix_mkfifo(&base.join(".git/FETCH_HEAD"));
        assert_eq!(upstream_of(&base).fetched, None, "FIFO não trava");

        // Fora de um branch (HEAD solto): sem branch de origem.
        repo.set_head_detached(head).unwrap();
        assert_eq!(upstream_of(&base).tracking, Tracking::None);
        let _ = fs::remove_dir_all(&base);
    }

    fn nix_mkfifo(path: &Path) {
        let c = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: caminho válido terminado em NUL.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    }

    #[test]
    fn branch_de_origem_vazio_e_danificado() {
        // Sem commits.
        let base = temp("upstream-vazio");
        git2::Repository::init(&base).unwrap();
        assert_eq!(upstream_of(&base).tracking, Tracking::None);
        // Configuração com merge estranho: não derruba.
        let mut cfg = fs::read_to_string(base.join(".git/config")).unwrap();
        cfg.push_str("[branch \"master\"]\n\tremote = nada\n\tmerge = \n[branch \"main\"]\n\tremote = nada\n\tmerge = \n");
        fs::write(base.join(".git/config"), cfg).unwrap();
        assert_eq!(upstream_of(&base).tracking, Tracking::None);
        // Não é repositório: erro, sem pânico.
        let fora = temp("upstream-fora");
        fs::create_dir_all(&fora).unwrap();
        assert!(read_upstream(&fora).is_err());
        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&fora);
    }

    #[test]
    fn saida_do_upstream_conferida() {
        let good = format!("{UPSTREAM_MAGIC}\nupstream ok 2 10 origin/ma\\xffin\nfetched 1700000000\nend\n");
        assert_eq!(
            decode_upstream(good.as_bytes()),
            Some(Upstream {
                tracking: Tracking::Ok { name: "origin/ma\u{fffd}in".into(), ahead: 2, behind: 10 },
                fetched: Some(1_700_000_000)
            })
        );
        let gone = format!("{UPSTREAM_MAGIC}\nupstream gone origin/x\nfetched none\nend\n");
        assert_eq!(decode_upstream(gone.as_bytes()).unwrap().tracking, Tracking::Gone("origin/x".into()));
        let none = format!("{UPSTREAM_MAGIC}\nupstream none\nfetched none\nend\n");
        assert_eq!(decode_upstream(none.as_bytes()).unwrap(), Upstream { tracking: Tracking::None, fetched: None });
        let bad = [
            good.replace(UPSTREAM_MAGIC, "colunas-git-upstream 2"),
            good.replace("upstream ok", "upstream yes"),
            good.replace("ok 2 10", "ok -2 10"),
            good.replace("ok 2 10", "ok +2 10"),
            good.replace("ok 2 10", "ok 2"),
            good.replace("ok 2 10", "ok 2 99999999999999999999999"),
            good.replace("origin/ma\\xffin", ""),
            good.replace("origin/ma\\xffin", "a\\x07b"),
            good.replace("origin/ma\\xffin", &"x".repeat(MAX_NAME + 1)),
            good.replace("fetched 1700000000", "fetched ontem"),
            good.replace("fetched 1700000000\n", ""),
            good.replace("end\n", ""),
            good.replace("end\n", "end\nmais\n"),
            good.replace("\nend\n", "\nend"),
            format!("{good}{}", "x".repeat(MAX_UPSTREAM_OUTPUT)),
            String::new(),
        ];
        for b in bad {
            assert_eq!(decode_upstream(b.as_bytes()), None, "{b:?}");
        }
        assert_eq!(decode_upstream(b"\xff\xfe"), None);
    }

    /// Autor e mensagem hostis num commit de verdade: nada de controles nem
    /// tamanho sem limite; a data que vier (até fora do comum) passa como número.
    #[test]
    fn autor_e_mensagem_hostis() {
        let base = temp("autor");
        let repo = git2::Repository::init(&base).unwrap();
        fs::write(base.join("a"), "a").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("a")).unwrap();
        let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
        let name = format!("Nome\x1b[31m\x07{}", "x".repeat(5000));
        let sig = git2::Signature::new(&name, "e@example.com", &git2::Time::new(-62_000_000_000, 0)).unwrap();
        let message = format!("Resumo\x1b]0;titulo\x07\n\n{}", "corpo\r\n".repeat(500));
        repo.commit(Some("HEAD"), &sig, &sig, &message, &tree, &[]).unwrap();
        let st = status_of(&base).unwrap();
        let commit = st.commit.unwrap();
        assert!(commit.author.starts_with("Nome [31m "), "{:?}", &commit.author[..20]);
        assert_eq!(commit.author.chars().count(), MAX_AUTHOR + 1);
        assert!(!commit.author.contains("e@example.com"), "sem e-mail");
        // A data como a libgit2 a lê de volta (ela mesma a trunca ao gravar).
        assert_eq!(commit.time, repo.head().unwrap().peel_to_commit().unwrap().author().when().seconds());
        assert!(!commit.message.chars().any(|c| c.is_control() && c != '\n'), "{:?}", commit.message);
        assert_eq!(commit.message.lines().count(), MAX_MESSAGE_LINES);
        assert!(commit.message.starts_with("Resumo ]0;titulo \n\ncorpo\ncorpo"));
        let _ = fs::remove_dir_all(&base);
    }

    /// Cada grupo do jeito do VS Code: o mesmo arquivo pode estar
    /// preparado e, mexido de novo, também não preparado.
    #[test]
    fn grupos_preparadas_nao_preparadas_e_novas() {
        let base = temp("grupos");
        let repo = git2::Repository::init(&base).unwrap();
        for name in ["duas-vezes.txt", "preparado.txt", "tirado.txt", "apagado.txt", "fica.txt"] {
            fs::write(base.join(name), "antes").unwrap();
        }
        commit_all(&repo, "um");
        fs::write(base.join("duas-vezes.txt"), "preparado").unwrap();
        fs::write(base.join("preparado.txt"), "preparado").unwrap();
        fs::write(base.join("adicionado.txt"), "novo").unwrap();
        let mut index = repo.index().unwrap();
        for name in ["duas-vezes.txt", "preparado.txt", "adicionado.txt"] {
            index.add_path(Path::new(name)).unwrap();
        }
        // "git rm --cached": sai do índice, fica na pasta.
        index.remove_path(Path::new("tirado.txt")).unwrap();
        index.write().unwrap();
        fs::write(base.join("duas-vezes.txt"), "mexido de novo").unwrap();
        fs::remove_file(base.join("apagado.txt")).unwrap();
        fs::write(base.join("nao-rastreado.txt"), "x").unwrap();
        let index_before = fs::read(base.join(".git/index")).unwrap();

        let st = status_of(&base).unwrap();
        let got: Vec<(Group, Change, String)> = st.entries.iter().map(|e| (e.group, e.change, e.display())).collect();
        assert_eq!(
            got,
            vec![
                (Group::Staged, Change::Added, "adicionado.txt".into()),
                (Group::Staged, Change::Modified, "duas-vezes.txt".into()),
                (Group::Staged, Change::Modified, "preparado.txt".into()),
                (Group::Staged, Change::Deleted, "tirado.txt".into()),
                (Group::Unstaged, Change::Deleted, "apagado.txt".into()),
                (Group::Unstaged, Change::Modified, "duas-vezes.txt".into()),
                (Group::Untracked, Change::Untracked, "nao-rastreado.txt".into()),
                (Group::Untracked, Change::Untracked, "tirado.txt".into()),
            ]
        );
        assert_eq!(st.counts, [0, 4, 2, 2]);
        assert_eq!(st.total, 6, "arquivos: duas-vezes e tirado.txt aparecem em dois grupos, contam uma vez");
        assert_eq!(st.lines(), 8);
        assert_eq!(fs::read(base.join(".git/index")).unwrap(), index_before, "índice não regravado");

        // A versão preparada de cada um.
        let index_file = |rel: &str| read_index_file(&base, Path::new(rel)).map(|o| decode_file(&o).unwrap().to_vec());
        assert_eq!(index_file("duas-vezes.txt").unwrap(), b"preparado", "a preparada, não a da pasta");
        assert_eq!(index_file("adicionado.txt").unwrap(), b"novo");
        assert_eq!(index_file("fica.txt").unwrap(), b"antes");
        assert_eq!(index_file("tirado.txt"), Err(ChildError::NotInIndex));
        assert_eq!(index_file("nao-rastreado.txt"), Err(ChildError::NotInIndex));
        for bad in ["", "/etc/passwd", "../fora", "a/../fica.txt", "./fica.txt"] {
            assert_eq!(read_index_file(&base, Path::new(bad)), Err(ChildError::Failed), "{bad:?}");
        }
        assert_eq!(fs::read(base.join(".git/index")).unwrap(), index_before, "índice não regravado");
        let _ = fs::remove_dir_all(&base);
    }

    /// Versão preparada binária, grande demais, atalho ou com conflito
    /// (sem estágio 0): recusada, sem derrubar nada.
    #[test]
    fn versao_preparada_recusada() {
        let base = temp("index-file");
        let repo = git2::Repository::init(&base).unwrap();
        fs::write(base.join("bin.dat"), b"\x00\x01").unwrap();
        fs::write(base.join("grande.txt"), vec![b'x'; MAX_FILE_BYTES as usize + 1]).unwrap();
        std::os::unix::fs::symlink("bin.dat", base.join("atalho")).unwrap();
        let mut index = repo.index().unwrap();
        for name in ["bin.dat", "grande.txt", "atalho"] {
            index.add_path(Path::new(name)).unwrap();
        }
        index.write().unwrap();
        let index_file = |rel: &str| read_index_file(&base, Path::new(rel));
        assert_eq!(index_file("bin.dat"), Err(ChildError::Binary));
        assert_eq!(index_file("grande.txt"), Err(ChildError::TooBig));
        assert_eq!(index_file("atalho"), Err(ChildError::NotAFile));
        // Sem repositório: não abre.
        let fora = temp("index-file-fora");
        fs::create_dir_all(&fora).unwrap();
        assert!(read_index_file(&fora, Path::new("a")).is_err());
        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&fora);
    }

    // ------------------------------------------------------------------
    // head-file: o arquivo como está no último commit
    // ------------------------------------------------------------------

    fn head_file(root: &Path, rel: &str) -> Result<Vec<u8>, ChildError> {
        read_head_file(root, Path::new(rel)).map(|out| decode_file(&out).expect("formato válido").to_vec())
    }

    #[test]
    fn versao_do_ultimo_commit() {
        let base = temp("head-file");
        let repo = git2::Repository::init(&base).unwrap();
        fs::create_dir_all(base.join("src")).unwrap();
        fs::write(base.join("src/a.rs"), "antes\n").unwrap();
        fs::write(base.join("bin.dat"), b"\x00\x01\x02").unwrap();
        fs::write(base.join("grande.txt"), vec![b'x'; MAX_FILE_BYTES as usize + 1]).unwrap();
        std::os::unix::fs::symlink("src/a.rs", base.join("atalho")).unwrap();
        let weird = std::ffi::OsStr::from_bytes(b"n\xffo \\ quebra\n.txt");
        fs::write(base.join(weird), "estranho").unwrap();
        commit_all(&repo, "um");
        fs::write(base.join("src/a.rs"), "depois\n").unwrap();
        fs::write(base.join("novo.txt"), "x").unwrap();

        assert_eq!(head_file(&base, "src/a.rs").unwrap(), b"antes\n", "a versão do commit, não a da pasta");
        assert_eq!(read_head_file(&base, Path::new(weird)).map(|o| decode_file(&o).unwrap().to_vec()).unwrap(), b"estranho");
        assert_eq!(head_file(&base, "novo.txt"), Err(ChildError::NotInHead));
        assert_eq!(head_file(&base, "src/nao-existe.rs"), Err(ChildError::NotInHead));
        assert_eq!(head_file(&base, "bin.dat"), Err(ChildError::Binary));
        assert_eq!(head_file(&base, "grande.txt"), Err(ChildError::TooBig));
        assert_eq!(head_file(&base, "atalho"), Err(ChildError::NotAFile));
        assert_eq!(head_file(&base, "src"), Err(ChildError::NotAFile));
        // Pedidos fora do formato: recusados antes de abrir o repositório.
        for bad in ["", "/etc/passwd", "../fora", "src/../src/a.rs", "./src/a.rs", "src//a.rs", "src/", "a\0b"] {
            assert_eq!(read_head_file(&base, Path::new(bad)), Err(ChildError::Failed), "{bad:?}");
        }
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn versao_sem_commits_e_submodulo() {
        let base = temp("head-file-vazio");
        let repo = git2::Repository::init(&base).unwrap();
        fs::write(base.join("a"), "a").unwrap();
        assert_eq!(head_file(&base, "a"), Err(ChildError::NotInHead));
        // Um submódulo (gitlink, modo 160000) no commit.
        fs::write(base.join("b"), "b").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("b")).unwrap();
        let mut sub = index.get_path(Path::new("b"), 0).unwrap();
        sub.path = b"sub".to_vec();
        sub.mode = 0o160000;
        sub.id = git2::Oid::from_str(&"1".repeat(40)).unwrap();
        index.add(&sub).unwrap();
        let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
        let sig = git2::Signature::now("Teste", "teste@example.com").unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "sub", &tree, &[]).unwrap();
        assert_eq!(head_file(&base, "sub"), Err(ChildError::NotAFile));
        assert_eq!(head_file(&base, "b").unwrap(), b"b");
        let _ = fs::remove_dir_all(&base);
    }

    /// Filtros configurados no repositório não rodam: vem o conteúdo cru.
    #[test]
    fn versao_sem_filtros() {
        let base = temp("head-file-filtro");
        let root = base.join("p");
        let repo = git2::Repository::init(&root).unwrap();
        let marker = base.join("executou");
        let cmd = format!("touch {}", marker.display());
        {
            let mut cfg = repo.config().unwrap();
            cfg.set_str("filter.mal.smudge", &cmd).unwrap();
            cfg.set_str("filter.mal.clean", &cmd).unwrap();
            cfg.set_bool("filter.mal.required", true).unwrap();
            cfg.set_str("core.autocrlf", "true").unwrap();
        }
        fs::write(root.join(".gitattributes"), "*.txt filter=mal ident\n").unwrap();
        fs::write(root.join("a.txt"), "linha\n$Id$\n").unwrap();
        let _ = commit_all(&repo, "um");
        let _ = fs::remove_file(&marker);
        assert_eq!(head_file(&root, "a.txt").unwrap(), b"linha\n$Id$\n");
        assert!(!marker.exists(), "algo do repositório foi executado");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn saida_do_head_file_conferida() {
        let ok = [FILE_MAGIC, b"texto"].concat();
        assert_eq!(decode_file(&ok), Some(&b"texto"[..]));
        assert_eq!(decode_file(FILE_MAGIC), Some(&b""[..]));
        assert_eq!(decode_file(b"texto"), None);
        assert_eq!(decode_file(&[FILE_MAGIC, b"a\0b"].concat()), None);
        let big = [FILE_MAGIC, &vec![b'x'; MAX_FILE_BYTES as usize + 1]].concat();
        assert_eq!(decode_file(&big), None);
        assert!(valid_file_request(Path::new("a/b.rs")));
        assert!(!valid_file_request(Path::new("pasta/")));
    }


    // ------------------------------------------------------------------
    // Operação em andamento e conflitos
    // ------------------------------------------------------------------

    /// Um merge com conflito de verdade (feito pela git2, só no teste).
    fn conflicted_merge(root: &Path) -> git2::Repository {
        let repo = git2::Repository::init(root).unwrap();
        fs::write(root.join("a.txt"), "base\n").unwrap();
        commit_all(&repo, "base");
        let base = repo.head().unwrap().peel_to_commit().unwrap();
        repo.branch("outro", &base, false).unwrap();
        fs::write(root.join("a.txt"), "daqui\n").unwrap();
        commit_all(&repo, "daqui");
        let main_ref = repo.head().unwrap().name().unwrap().to_string();
        repo.set_head("refs/heads/outro").unwrap();
        repo.checkout_head(Some(git2::build::CheckoutBuilder::new().force())).unwrap();
        fs::write(root.join("a.txt"), "de lá\n").unwrap();
        commit_all(&repo, "de lá");
        let theirs = repo.head().unwrap().peel_to_commit().unwrap();
        repo.set_head(&main_ref).unwrap();
        repo.checkout_head(Some(git2::build::CheckoutBuilder::new().force())).unwrap();
        let annotated = repo.find_annotated_commit(theirs.id()).unwrap();
        repo.merge(&[&annotated], None, None).unwrap();
        drop((base, theirs, annotated));
        repo
    }

    #[test]
    fn merge_com_conflito() {
        let base = temp("merge");
        let _repo = conflicted_merge(&base);
        fs::write(base.join("novo.txt"), "x").unwrap();
        let st = status_of(&base).unwrap();
        assert_eq!(st.in_progress, Some(InProgress::Merge));
        assert_eq!(st.conflicts(), 1);
        assert_eq!(st.entries[0], Entry { group: Group::Conflicted, change: Change::Conflicted, path: "a.txt".into() });
        assert_eq!(st.total, 2);
        let _ = fs::remove_dir_all(&base);
    }

    /// Os com conflito aparecem mesmo com mais alterações que o limite.
    #[test]
    fn conflito_nunca_fica_de_fora_da_lista() {
        let base = temp("merge-muitos");
        let _repo = conflicted_merge(&base);
        for i in 0..1500 {
            fs::write(base.join(format!("0000-{i:04}")), "x").unwrap();
        }
        let st = status_of(&base).unwrap();
        assert_eq!(st.entries.len(), MAX_ENTRIES);
        assert_eq!(st.entries[0].path, Path::new("a.txt"), "o conflito vem primeiro, antes de 0000-…");
        assert_eq!((st.total, st.conflicts()), (1501, 1));
        let _ = fs::remove_dir_all(&base);
    }

    /// Rebase e bisect são reconhecidos pelos arquivos que o Git deixa.
    #[test]
    fn rebase_e_bisect_em_andamento() {
        let base = temp("estado");
        let repo = git2::Repository::init(&base).unwrap();
        fs::write(base.join("a"), "a").unwrap();
        commit_all(&repo, "um");
        assert_eq!(status_of(&base).unwrap().in_progress, None);
        fs::create_dir_all(base.join(".git/rebase-merge")).unwrap();
        assert_eq!(status_of(&base).unwrap().in_progress, Some(InProgress::Rebase));
        fs::remove_dir_all(base.join(".git/rebase-merge")).unwrap();
        fs::write(base.join(".git/BISECT_LOG"), "").unwrap();
        assert_eq!(status_of(&base).unwrap().in_progress, Some(InProgress::Bisect));
        fs::remove_file(base.join(".git/BISECT_LOG")).unwrap();
        fs::write(base.join(".git/CHERRY_PICK_HEAD"), format!("{}\n", repo.head().unwrap().target().unwrap())).unwrap();
        assert_eq!(status_of(&base).unwrap().in_progress, Some(InProgress::CherryPick));
        let _ = fs::remove_dir_all(&base);
    }

}
