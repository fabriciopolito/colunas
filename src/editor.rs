//! Núcleo do editor de texto: decide se um arquivo pode ser editado e
//! salva as alterações com segurança. Não tem interface; a janela de
//! edição usa estas funções.
//!
//! Regras (na dúvida, não edita):
//! - só arquivos locais (nada de rede nem FUSE), comuns, de um nome só (sem
//!   atalhos nem hardlinks), do usuário atual e de um grupo dele, com até
//!   1 MiB, nome que comporte o sufixo da cópia e de um formato da lista;
//! - só UTF-8 (com ou sem BOM), sem bytes nulos, com um tipo só de quebra
//!   de linha (LF ou CRLF); BOM, quebras e a quebra final são preservados;
//! - JSON só se o original for JSON válido, e só salva JSON válido.
//!
//! Salvar: confere se o arquivo mudou no disco desde que foi aberto
//! (mesmo arquivo, mesmo conteúdo byte a byte, sem nome novo), grava um
//! temporário na mesma pasta com o grupo, as permissões, a ACL e os
//! atributos estendidos (etiquetas, origem) do original — sem a ACL padrão
//! que a pasta daria a um arquivo novo — e troca de uma vez com `rename`.
//! Qualquer falha deixa o original intacto.

use std::ffi::{CString, OsString};
use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// Maior arquivo que pode ser editado.
pub const MAX_BYTES: u64 = 1024 * 1024;

const BOM: &[u8] = b"\xEF\xBB\xBF";

/// Extensões que podem ser editadas (comparadas em minúsculas).
const EXTENSIONS: &[&str] = &[
    // Texto e documentos
    "txt", "text", "md", "markdown", "rst", "adoc", "asciidoc", "org", "tex", "log", "nfo",
    // Dados e configuração
    "json", "csv", "tsv", "xml", "yaml", "yml", "toml", "ini", "cfg", "conf", "properties", "env",
    "desktop", "service",
    // Legendas e tradução
    "srt", "vtt", "po", "pot",
    // Web
    "html", "htm", "css", "scss", "sass", "less", "js", "mjs", "cjs", "ts", "tsx", "jsx", "vue",
    "svelte",
    // Código
    "py", "rb", "pl", "php", "lua", "rs", "go", "c", "h", "cpp", "hpp", "cc", "cs", "java", "kt",
    "kts", "swift", "dart", "r", "sql",
    // Scripts
    "sh", "bash", "zsh", "fish", "ps1", "bat",
];

/// Nomes (sem extensão) que podem ser editados, comparados em minúsculas.
const NAMES: &[&str] = &[
    "makefile", "gnumakefile", "dockerfile", "readme", "license", "changelog", "authors",
    ".gitignore", ".gitattributes", ".editorconfig", ".dockerignore", ".env",
];

/// Maior sufixo que a cópia do original acrescenta ao nome.
const BACKUP_SUFFIX_MAX: usize = " (original 100)".len();
/// Maior nome de arquivo aceito pelos sistemas de arquivos do Linux.
const NAME_MAX: usize = 255;

/// O nome (e o lugar) do arquivo permitem edição? Arquivos de lock e o
/// que fica dentro de uma pasta `.git` nunca.
pub fn allowed_name(path: &Path) -> bool {
    if path.components().any(|c| c.as_os_str() == ".git") {
        return false;
    }
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let lower = name.to_lowercase();
    if lower.ends_with(".lock") || lower == "package-lock.json" {
        return false;
    }
    if NAMES.contains(&lower.as_str()) {
        return true;
    }
    Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| EXTENSIONS.contains(&ext.to_lowercase().as_str()))
}

// ----------------------------------------------------------------------
// Motivos e erros
// ----------------------------------------------------------------------

/// Por que um arquivo abre só para leitura.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Blocked {
    NotRegular,
    Symlink,
    HardLink,
    TooBig,
    TypeNotAllowed,
    NotOwner,
    /// O grupo do arquivo não é um grupo do usuário (salvar o perderia).
    ForeignGroup,
    /// Pasta de rede ou montada por FUSE (sftp, smb, gvfs...).
    RemoteFs,
    /// O nome não comporta o sufixo da cópia "(original N)".
    NameTooLong,
    NotWritable,
    DirNotWritable,
    Binary,
    NotUtf8,
    OldLineEndings,
    MixedLineEndings,
    JsonNotStrict,
    /// O arquivo mudou enquanto era lido.
    Changed,
    Io(String),
}

impl Blocked {
    pub fn message(&self) -> String {
        match self {
            Blocked::NotRegular => tr!("Não é um arquivo comum").to_string(),
            Blocked::Symlink => tr!("É um link simbólico; edite o arquivo original").to_string(),
            Blocked::HardLink => {
                tr!("O arquivo tem outros nomes (hardlinks); salvar separaria as cópias").to_string()
            }
            Blocked::TooBig => tr!("Arquivo grande demais para editar (limite: {})", crate::util::format_size(MAX_BYTES)),
            Blocked::TypeNotAllowed => tr!("Este tipo de arquivo não pode ser editado aqui").to_string(),
            Blocked::NotOwner => tr!("O arquivo pertence a outro usuário").to_string(),
            Blocked::ForeignGroup => tr!("O arquivo é de um grupo do qual você não faz parte").to_string(),
            Blocked::RemoteFs => tr!("O arquivo está numa pasta de rede ou montada por FUSE").to_string(),
            Blocked::NameTooLong => tr!("O nome do arquivo é longo demais para salvar com segurança").to_string(),
            Blocked::NotWritable => tr!("Sem permissão para alterar o arquivo").to_string(),
            Blocked::DirNotWritable => tr!("Sem permissão para gravar na pasta do arquivo").to_string(),
            Blocked::Binary => tr!("O arquivo tem conteúdo binário").to_string(),
            Blocked::NotUtf8 => tr!("A codificação não é UTF-8").to_string(),
            Blocked::OldLineEndings => tr!("Quebras de linha no formato antigo (CR)").to_string(),
            Blocked::MixedLineEndings => tr!("Quebras de linha misturadas (LF e CRLF)").to_string(),
            Blocked::JsonNotStrict => tr!("JSON com comentários ou fora do padrão").to_string(),
            Blocked::Changed => tr!("O arquivo mudou enquanto era lido; tente de novo").to_string(),
            Blocked::Io(msg) => tr!("Não foi possível ler o arquivo: {}", msg),
        }
    }
}

/// Por que o salvamento não aconteceu (o original fica como estava).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveError {
    /// O arquivo mudou no disco depois de aberto.
    Conflict,
    /// O arquivo não existe mais no disco.
    Gone,
    /// O arquivo ganhou outro nome (hardlink) depois de aberto.
    HardLink,
    Nul,
    TooBig,
    Json { line: usize, column: usize },
    Io(String),
}

impl SaveError {
    pub fn message(&self) -> String {
        match self {
            SaveError::Conflict => tr!("O arquivo mudou no disco depois de aberto").to_string(),
            SaveError::Gone => tr!("O arquivo não existe mais no disco").to_string(),
            SaveError::HardLink => tr!("O arquivo ganhou outro nome (hardlink) depois de aberto").to_string(),
            SaveError::Nul => tr!("O texto tem caracteres nulos").to_string(),
            SaveError::TooBig => tr!("O texto passou do limite de {}", crate::util::format_size(MAX_BYTES)),
            SaveError::Json { line, column } => tr!("JSON inválido na linha {}, coluna {}", line, column),
            SaveError::Io(msg) => tr!("Não foi possível salvar: {}", msg),
        }
    }
}

fn io_message(e: io::Error) -> String {
    crate::file_ops::io_error(e).message().to_string()
}

// ----------------------------------------------------------------------
// Abrir
// ----------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineEnding {
    Lf,
    Crlf,
    /// O arquivo não tem nenhuma quebra de linha (linhas novas usam LF).
    None,
}

/// Retrato do arquivo no disco, para saber se ele mudou.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    dev: u64,
    ino: u64,
    size: u64,
    mtime: i64,
    mtime_ns: i64,
}

fn stamp(m: &Metadata) -> Stamp {
    Stamp { dev: m.dev(), ino: m.ino(), size: m.len(), mtime: m.mtime(), mtime_ns: m.mtime_nsec() }
}

/// Arquivo aberto para edição.
#[derive(Debug, Clone)]
pub struct Opened {
    pub path: PathBuf,
    /// Texto sem BOM e com as quebras como `\n` (o que vai para a caixa de texto).
    pub text: String,
    pub bom: bool,
    pub eol: LineEnding,
    pub final_newline: bool,
    pub is_json: bool,
    /// Bytes exatos do arquivo quando foi aberto (ou salvo pela última vez).
    original: Vec<u8>,
    stamp: Stamp,
}

/// Lê o arquivo e confere tudo. `Err` diz por que ele abre só para leitura.
pub fn open(path: &Path) -> Result<Opened, Blocked> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| Blocked::Io(io_message(e)))?;
    let kind = meta.file_type();
    if kind.is_symlink() {
        return Err(Blocked::Symlink);
    }
    if !kind.is_file() {
        return Err(Blocked::NotRegular);
    }
    if !allowed_name(path) {
        return Err(Blocked::TypeNotAllowed);
    }
    if path.file_name().map_or(0, |n| n.len()) + BACKUP_SUFFIX_MAX > NAME_MAX {
        return Err(Blocked::NameTooLong);
    }
    // Na dúvida (não deu para saber onde está), não edita.
    if remote_or_fuse(path).unwrap_or(true) {
        return Err(Blocked::RemoteFs);
    }
    if meta.nlink() > 1 {
        return Err(Blocked::HardLink);
    }
    if meta.len() > MAX_BYTES {
        return Err(Blocked::TooBig);
    }
    // SAFETY: geteuid não falha nem recebe ponteiros.
    if meta.uid() != unsafe { libc::geteuid() } {
        return Err(Blocked::NotOwner);
    }
    if !user_in_group(meta.gid()) {
        return Err(Blocked::ForeignGroup);
    }
    if !writable(path) {
        return Err(Blocked::NotWritable);
    }
    if !writable(parent(path)) {
        return Err(Blocked::DirNotWritable);
    }
    let bytes = match read_checked(path, stamp(&meta)) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Err(Blocked::Changed),
        Err(e) => return Err(Blocked::Io(io_message(e))),
    };
    if bytes.len() as u64 > MAX_BYTES {
        return Err(Blocked::TooBig);
    }
    let is_json = is_json(path);
    let decoded = decode(&bytes, is_json)?;
    Ok(Opened {
        path: path.to_path_buf(),
        text: decoded.text,
        bom: decoded.bom,
        eol: decoded.eol,
        final_newline: decoded.final_newline,
        is_json,
        original: bytes,
        stamp: stamp(&meta),
    })
}

fn is_json(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("json"))
}

fn parent(path: &Path) -> &Path {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    }
}

fn writable(path: &Path) -> bool {
    let Ok(c) = CString::new(path.as_os_str().as_bytes()) else { return false };
    // SAFETY: `c` é uma CString válida durante a chamada.
    unsafe { libc::access(c.as_ptr(), libc::W_OK) == 0 }
}

/// O usuário faz parte do grupo `gid`? (Só assim o arquivo salvo pode
/// continuar com o grupo do original.)
fn user_in_group(gid: u32) -> bool {
    // SAFETY: getegid/geteuid não falham nem recebem ponteiros.
    if unsafe { libc::getegid() } == gid || unsafe { libc::geteuid() } == 0 {
        return true;
    }
    // SAFETY: com tamanho 0 o kernel só informa quantos grupos há.
    let n = unsafe { libc::getgroups(0, std::ptr::null_mut()) };
    if n <= 0 {
        return false;
    }
    let mut groups = vec![0 as libc::gid_t; n as usize];
    // SAFETY: `groups` tem espaço para `n` grupos.
    let n = unsafe { libc::getgroups(n, groups.as_mut_ptr()) };
    if n < 0 {
        return false;
    }
    groups.truncate(n as usize);
    groups.contains(&gid)
}

/// O arquivo está num sistema de arquivos de rede ou FUSE (gvfs, sshfs,
/// rclone, ntfs-3g...)? Neles a troca atômica e a conferência de
/// conflito não são garantidas.
fn remote_or_fuse(path: &Path) -> io::Result<bool> {
    let c = CString::new(path.as_os_str().as_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    // SAFETY: `st` é preenchido pelo kernel; `c` é válida durante a chamada.
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(is_remote_fs_type(st.f_type as u64))
}

fn is_remote_fs_type(magic: u64) -> bool {
    const REMOTE: &[u64] = &[
        0x6573_5546, // FUSE (gvfs, sshfs, rclone, ntfs-3g...)
        0x6969,      // NFS
        0x517B,      // SMB
        0xFF53_4D42, // CIFS
        0xFE53_4D42, // SMB2
        0x0102_1997, // 9P
        0x00C3_6400, // Ceph
        0x7375_7245, // Coda
        0x5346_414F, // AFS
        0x6B41_4653, // kAFS
    ];
    REMOTE.contains(&(magic & 0xFFFF_FFFF))
}

/// Lê o arquivo inteiro (até MAX_BYTES + 1), sem seguir links, e só se
/// ele ainda for o mesmo de `expected`. `Ok(None)`: mudou.
fn read_checked(path: &Path, expected: Stamp) -> io::Result<Option<Vec<u8>>> {
    let file = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(path)?;
    if stamp(&file.metadata()?) != expected {
        return Ok(None);
    }
    let mut bytes = Vec::with_capacity(expected.size as usize);
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

struct Decoded {
    text: String,
    bom: bool,
    eol: LineEnding,
    final_newline: bool,
}

fn decode(bytes: &[u8], is_json: bool) -> Result<Decoded, Blocked> {
    // UTF-16/UTF-32 com BOM têm bytes nulos, mas o problema é a codificação.
    if bytes.starts_with(b"\xFF\xFE") || bytes.starts_with(b"\xFE\xFF") || bytes.starts_with(b"\0\0\xFE\xFF") {
        return Err(Blocked::NotUtf8);
    }
    if bytes.contains(&0) {
        return Err(Blocked::Binary);
    }
    let bom = bytes.starts_with(BOM);
    let body = if bom { &bytes[BOM.len()..] } else { bytes };
    let text = std::str::from_utf8(body).map_err(|_| Blocked::NotUtf8)?;
    let eol = detect_eol(body)?;
    let text = if eol == LineEnding::Crlf { text.replace("\r\n", "\n") } else { text.to_string() };
    if is_json && serde_json::from_str::<serde_json::Value>(&text).is_err() {
        return Err(Blocked::JsonNotStrict);
    }
    Ok(Decoded { final_newline: text.ends_with('\n'), text, bom, eol })
}

fn detect_eol(bytes: &[u8]) -> Result<LineEnding, Blocked> {
    let (mut lf, mut crlf) = (false, false);
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\r' if bytes.get(i + 1) == Some(&b'\n') => {
                crlf = true;
                i += 1;
            }
            b'\r' => return Err(Blocked::OldLineEndings),
            b'\n' => lf = true,
            _ => {}
        }
        i += 1;
    }
    match (lf, crlf) {
        (true, true) => Err(Blocked::MixedLineEndings),
        (true, false) => Ok(LineEnding::Lf),
        (false, true) => Ok(LineEnding::Crlf),
        (false, false) => Ok(LineEnding::None),
    }
}

// ----------------------------------------------------------------------
// Salvar
// ----------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveMode {
    Overwrite,
    /// Guarda o original como "nome (original).ext" antes de trocar.
    KeepCopy,
}

impl Opened {
    /// O texto da caixa, salvo agora, mudaria o arquivo? Compara o texto
    /// como ele seria gravado: uma quebra final que o salvamento devolve
    /// não conta como alteração.
    pub fn is_changed(&self, text: &str) -> bool {
        self.normalize(text) != self.text
    }

    /// Quebras como `\n` (texto colado com CRLF ou CR também) e a quebra
    /// final como no original.
    fn normalize(&self, text: &str) -> String {
        let mut text = text.replace("\r\n", "\n").replace('\r', "\n");
        if self.final_newline && !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text
    }

    /// Texto da caixa → bytes para o disco, no formato do original.
    /// Devolve também o texto normalizado (o novo "original" da caixa).
    fn encode(&self, text: &str) -> Result<(Vec<u8>, String), SaveError> {
        let text = self.normalize(text);
        if text.contains('\0') {
            return Err(SaveError::Nul);
        }
        if self.is_json {
            if let Err(e) = serde_json::from_str::<serde_json::Value>(&text) {
                return Err(SaveError::Json { line: e.line(), column: e.column() });
            }
        }
        let mut bytes = Vec::with_capacity(text.len() + 3);
        if self.bom {
            bytes.extend_from_slice(BOM);
        }
        if self.eol == LineEnding::Crlf {
            bytes.extend_from_slice(text.replace('\n', "\r\n").as_bytes());
        } else {
            bytes.extend_from_slice(text.as_bytes());
        }
        if bytes.len() as u64 > MAX_BYTES {
            return Err(SaveError::TooBig);
        }
        Ok((bytes, text))
    }

    /// Salva `text` por cima do original. Com `KeepCopy`, devolve onde
    /// ficou a cópia do original. Em qualquer erro o original fica intacto.
    pub fn save(&mut self, text: &str, mode: SaveMode) -> Result<Option<PathBuf>, SaveError> {
        let (data, normalized) = self.encode(text)?;

        // Conflito: ainda é o mesmo arquivo (mesmo inode), com o mesmo
        // conteúdo? Só a data mudar (um `touch`) não é conflito.
        let meta = match std::fs::symlink_metadata(&self.path) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(SaveError::Gone),
            Err(e) => return Err(SaveError::Io(io_message(e))),
        };
        let now = stamp(&meta);
        if !meta.file_type().is_file() || now.dev != self.stamp.dev || now.ino != self.stamp.ino {
            return Err(SaveError::Conflict);
        }
        match read_checked(&self.path, now) {
            Ok(Some(bytes)) if bytes == self.original => {}
            Ok(_) => return Err(SaveError::Conflict),
            Err(e) => return Err(SaveError::Io(io_message(e))),
        }
        // Salvar trocaria só este nome e separaria os outros.
        if meta.nlink() > 1 {
            return Err(SaveError::HardLink);
        }

        let dir = parent(&self.path);
        let (tmp, file) = create_temp(dir).map_err(|e| SaveError::Io(io_message(e)))?;
        let result = (|| -> io::Result<(Option<PathBuf>, Stamp)> {
            let mut file = &file; // `Write` é implementado para `&File`
            file.write_all(&data)?;
            copy_metadata(&self.path, &meta, file)?;
            file.sync_all()?;
            let new_stamp = stamp(&file.metadata()?);
            let backup = match mode {
                SaveMode::KeepCopy => Some(make_backup(&self.path, &self.original, &meta)?),
                SaveMode::Overwrite => None,
            };
            if let Err(e) = std::fs::rename(&tmp, &self.path) {
                if let Some(b) = &backup {
                    let _ = std::fs::remove_file(b);
                }
                return Err(e);
            }
            // O arquivo já está salvo; gravar a pasta no disco é um extra.
            let _ = File::open(dir).and_then(|d| d.sync_all());
            Ok((backup, new_stamp))
        })();
        drop(file);
        match result {
            Ok((backup, new_stamp)) => {
                self.original = data;
                self.stamp = new_stamp;
                self.text = normalized;
                Ok(backup)
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                Err(SaveError::Io(io_message(e)))
            }
        }
    }
}

/// "nome (original).ext", "nome (original 2).ext"...
pub fn backup_path(path: &Path, n: u32) -> PathBuf {
    let stem = path.file_stem().unwrap_or_default();
    let mut name = OsString::from(stem);
    if n == 1 {
        name.push(" (original)");
    } else {
        name.push(format!(" (original {n})"));
    }
    if let Some(ext) = path.extension() {
        name.push(".");
        name.push(ext);
    }
    path.with_file_name(name)
}

/// Guarda o original com um nome livre, sem nunca sobrescrever. Usa um
/// hardlink (instantâneo, mantém datas e atributos); se o disco não
/// aceitar, grava uma cópia dos bytes conferidos.
fn make_backup(path: &Path, original: &[u8], meta: &Metadata) -> io::Result<PathBuf> {
    let mut link = true;
    for n in 1..=100 {
        let candidate = backup_path(path, n);
        if link {
            match std::fs::hard_link(path, &candidate) {
                Ok(()) => return Ok(candidate),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e)
                    if matches!(
                        e.raw_os_error(),
                        Some(libc::EPERM) | Some(libc::EOPNOTSUPP) | Some(libc::EMLINK)
                    ) =>
                {
                    link = false
                }
                Err(e) => return Err(e),
            }
        }
        match OpenOptions::new().write(true).create_new(true).mode(0o600).open(&candidate) {
            Ok(mut f) => {
                let written = (|| {
                    f.write_all(original)?;
                    copy_metadata(path, meta, &f)?;
                    f.sync_all()
                })();
                if let Err(e) = written {
                    let _ = std::fs::remove_file(&candidate);
                    return Err(e);
                }
                return Ok(candidate);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::from_raw_os_error(libc::EEXIST))
}

/// Arquivo temporário novo na pasta, com nome curto (cabe mesmo quando o
/// nome do original é longo), só o dono lê (0600).
fn create_temp(dir: &Path) -> io::Result<(PathBuf, File)> {
    for n in 1..=100 {
        let tmp = dir.join(format!(".colunas-editor-{}-{n}.parcial", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp) {
            Ok(file) => return Ok((tmp, file)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::from_raw_os_error(libc::EEXIST))
}

/// Deixa `dst` com os metadados de `src`: grupo, permissões, ACL e
/// atributos estendidos. A ordem importa: a troca de grupo limpa os bits
/// setuid/setgid, então as permissões vêm depois; a ACL padrão que a
/// pasta deu ao arquivo novo sai antes de copiar a do original.
fn copy_metadata(src: &Path, meta: &Metadata, dst: &File) -> io::Result<()> {
    remove_inherited_acl(dst)?;
    std::os::unix::fs::fchown(dst, None, Some(meta.gid()))?;
    dst.set_permissions(std::fs::Permissions::from_mode(meta.mode() & 0o7777))?;
    copy_xattrs(src, dst)
}

/// Tira a ACL que o arquivo novo herdou da ACL padrão da pasta.
fn remove_inherited_acl(dst: &File) -> io::Result<()> {
    let name = CString::new("system.posix_acl_access").expect("nome sem nulo");
    // SAFETY: o descritor é válido enquanto `dst` existir; `name` é válida.
    let r = unsafe { libc::fremovexattr(dst.as_raw_fd(), name.as_ptr()) };
    if r < 0 {
        let err = io::Error::last_os_error();
        // Sem ACL, ou o sistema de arquivos não tem ACL: nada a tirar.
        if !matches!(err.raw_os_error(), Some(libc::ENODATA) | Some(libc::EOPNOTSUPP)) {
            return Err(err);
        }
    }
    Ok(())
}

/// Copia os atributos estendidos do usuário (etiquetas, origem do
/// download...) e as ACLs de `src` para `dst`. Os de segurança o sistema
/// põe sozinho no arquivo novo.
fn copy_xattrs(src: &Path, dst: &File) -> io::Result<()> {
    let p = CString::new(src.as_os_str().as_bytes())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let names = loop {
        // SAFETY: com tamanho 0 o kernel só informa o tamanho da lista.
        let size = unsafe { libc::listxattr(p.as_ptr(), std::ptr::null_mut(), 0) };
        if size < 0 {
            let err = io::Error::last_os_error();
            return match err.raw_os_error() {
                Some(libc::ENOTSUP) => Ok(()),
                _ => Err(err),
            };
        }
        if size == 0 {
            return Ok(());
        }
        let mut buf = vec![0u8; size as usize];
        // SAFETY: `buf` tem `buf.len()` bytes.
        let n = unsafe { libc::listxattr(p.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::ERANGE) {
                continue; // a lista mudou entre as duas leituras
            }
            return Err(err);
        }
        buf.truncate(n as usize);
        break buf;
    };
    for name in names.split(|&b| b == 0).filter(|n| !n.is_empty()) {
        if !(name.starts_with(b"user.") || name.starts_with(b"system.posix_acl_")) {
            continue;
        }
        let Ok(attr) = CString::new(name) else { continue };
        let value = loop {
            // SAFETY: ponteiros válidos; com tamanho 0 só informa o tamanho.
            let size = unsafe { libc::getxattr(p.as_ptr(), attr.as_ptr(), std::ptr::null_mut(), 0) };
            if size < 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::ENODATA) {
                    break None; // sumiu no meio do caminho
                }
                return Err(err);
            }
            let mut buf = vec![0u8; size as usize];
            // SAFETY: `buf` tem `buf.len()` bytes.
            let n = unsafe { libc::getxattr(p.as_ptr(), attr.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
            if n < 0 {
                let err = io::Error::last_os_error();
                match err.raw_os_error() {
                    Some(libc::ERANGE) => continue,
                    Some(libc::ENODATA) => break None,
                    _ => return Err(err),
                }
            }
            buf.truncate(n as usize);
            break Some(buf);
        };
        let Some(value) = value else { continue };
        // SAFETY: o descritor é válido enquanto `dst` existir; `value` tem `value.len()` bytes.
        let r = unsafe {
            libc::fsetxattr(dst.as_raw_fd(), attr.as_ptr(), value.as_ptr().cast(), value.len(), 0)
        };
        if r < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("colunas-teste-editor-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    /// Nada de temporários esquecidos na pasta.
    fn no_partials(dir: &Path) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().to_string();
            assert!(!name.ends_with(".parcial"), "sobrou temporário: {name}");
        }
    }

    #[test]
    fn nomes_permitidos() {
        for ok in ["a.txt", "A.TXT", "notas.md", "dados.json", "x.csv", "script.sh", "Makefile", ".gitignore", "main.rs"] {
            assert!(allowed_name(Path::new(ok)), "{ok} deveria ser permitido");
        }
        for no in ["foto.png", "a.exe", "sem_extensao", "Cargo.lock", "yarn.lock", "package-lock.json",
                   "/x/.git/config.txt", "desenho.svg", "nb.ipynb", ".bashrc"] {
            assert!(!allowed_name(Path::new(no)), "{no} deveria ser bloqueado");
        }
    }

    #[test]
    fn lf_com_quebra_final_continua_igual() {
        let dir = temp_dir("lf");
        let path = write(&dir, "a.txt", b"um\ndois\n");
        let mut f = open(&path).unwrap();
        assert_eq!(f.text, "um\ndois\n");
        assert_eq!(f.eol, LineEnding::Lf);
        assert!(f.final_newline && !f.bom);
        assert!(!f.is_changed("um\ndois\n"));
        assert!(f.is_changed("um\ntrês\n"));
        // Sem a quebra final, salvar daria o mesmo arquivo: não é alteração.
        assert!(!f.is_changed("um\ndois"));
        // O usuário apagou a quebra final: ela volta, como no original.
        f.save("um\ntrês", SaveMode::Overwrite).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"um\ntr\xC3\xAAs\n");
        assert!(!f.is_changed("um\ntrês\n"));
        no_partials(&dir);
    }

    #[test]
    fn crlf_e_bom_sao_preservados() {
        let dir = temp_dir("crlf");
        let path = write(&dir, "w.txt", b"\xEF\xBB\xBFa\r\nb\r\n");
        let mut f = open(&path).unwrap();
        assert_eq!(f.text, "a\nb\n");
        assert!(f.bom);
        assert_eq!(f.eol, LineEnding::Crlf);
        // Texto colado com \r\n também vira CRLF, sem quebra misturada.
        f.save("a\nb\r\nc\n", SaveMode::Overwrite).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"\xEF\xBB\xBFa\r\nb\r\nc\r\n");
    }

    #[test]
    fn sem_quebra_final_continua_sem() {
        let dir = temp_dir("semfinal");
        let path = write(&dir, "a.txt", b"linha");
        let mut f = open(&path).unwrap();
        assert_eq!(f.eol, LineEnding::None);
        assert!(!f.final_newline);
        f.save("linha 2", SaveMode::Overwrite).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"linha 2");
    }

    #[test]
    fn arquivo_vazio_pode_ser_editado() {
        let dir = temp_dir("vazio");
        let path = write(&dir, "a.txt", b"");
        let mut f = open(&path).unwrap();
        f.save("novo\n", SaveMode::Overwrite).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"novo\n");
    }

    #[test]
    fn bloqueios_de_conteudo() {
        let dir = temp_dir("conteudo");
        let cases: &[(&str, &[u8], Blocked)] = &[
            ("nulo.txt", b"a\0b", Blocked::Binary),
            ("latin1.txt", b"caf\xE9\n", Blocked::NotUtf8),
            ("misto.txt", b"a\nb\r\n", Blocked::MixedLineEndings),
            ("mac.txt", b"a\rb\r", Blocked::OldLineEndings),
            ("coment.json", b"{ // nada\n}\n", Blocked::JsonNotStrict),
            ("vazio.json", b"", Blocked::JsonNotStrict),
            ("foto.png", b"texto", Blocked::TypeNotAllowed),
        ];
        for (name, bytes, want) in cases {
            let path = write(&dir, name, bytes);
            assert_eq!(open(&path).unwrap_err(), *want, "{name}");
        }
        let big = write(&dir, "grande.txt", &vec![b'a'; MAX_BYTES as usize + 1]);
        assert_eq!(open(&big).unwrap_err(), Blocked::TooBig);
        let exact = write(&dir, "limite.txt", &vec![b'a'; MAX_BYTES as usize]);
        assert!(open(&exact).is_ok());
    }

    #[test]
    fn bloqueios_do_disco() {
        let dir = temp_dir("disco");
        let real = write(&dir, "real.txt", b"x\n");
        let link = dir.join("atalho.txt");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(open(&link).unwrap_err(), Blocked::Symlink);

        let hard = dir.join("outro_nome.txt");
        std::fs::hard_link(&real, &hard).unwrap();
        assert_eq!(open(&real).unwrap_err(), Blocked::HardLink);
        std::fs::remove_file(&hard).unwrap();
        assert!(open(&real).is_ok());

        let folder = dir.join("pasta.txt");
        std::fs::create_dir(&folder).unwrap();
        assert_eq!(open(&folder).unwrap_err(), Blocked::NotRegular);

        // Permissões não valem para o root.
        // SAFETY: geteuid não falha nem recebe ponteiros.
        if unsafe { libc::geteuid() } != 0 {
            let ro = write(&dir, "leitura.txt", b"x\n");
            std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o444)).unwrap();
            assert_eq!(open(&ro).unwrap_err(), Blocked::NotWritable);

            let locked = dir.join("trancada");
            std::fs::create_dir(&locked).unwrap();
            let inside = write(&locked, "a.txt", b"x\n");
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
            assert_eq!(open(&inside).unwrap_err(), Blocked::DirNotWritable);
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    #[test]
    fn conflito_nao_sobrescreve() {
        let dir = temp_dir("conflito");
        let path = write(&dir, "a.txt", b"original\n");
        let mut f = open(&path).unwrap();
        // Outro programa mudou o arquivo depois de aberto.
        std::fs::write(&path, b"de fora\n").unwrap();
        assert_eq!(f.save("meu\n", SaveMode::Overwrite), Err(SaveError::Conflict));
        assert_eq!(std::fs::read(&path).unwrap(), b"de fora\n");
        // Mesmo tamanho, conteúdo diferente: a comparação byte a byte pega.
        let path2 = write(&dir, "b.txt", b"aaaa\n");
        let mut g = open(&path2).unwrap();
        let mut h = OpenOptions::new().write(true).open(&path2).unwrap();
        h.write_all(b"bbbb\n").unwrap();
        drop(h);
        assert_eq!(g.save("meu\n", SaveMode::Overwrite), Err(SaveError::Conflict));
        assert_eq!(std::fs::read(&path2).unwrap(), b"bbbb\n");
        no_partials(&dir);
    }

    #[test]
    fn arquivo_apagado() {
        let dir = temp_dir("apagado");
        let path = write(&dir, "a.txt", b"x\n");
        let mut f = open(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(f.save("y\n", SaveMode::Overwrite), Err(SaveError::Gone));
        assert!(!path.exists());
        no_partials(&dir);
    }

    #[test]
    fn json_invalido_nao_salva() {
        let dir = temp_dir("json");
        let path = write(&dir, "c.json", b"{\"a\": 1}\n");
        let mut f = open(&path).unwrap();
        let err = f.save("{\"a\": 1,\n \"b\": }\n", SaveMode::Overwrite).unwrap_err();
        assert!(matches!(err, SaveError::Json { line: 2, .. }), "{err:?}");
        assert_eq!(std::fs::read(&path).unwrap(), b"{\"a\": 1}\n");
        f.save("{\"a\": 2}\n", SaveMode::Overwrite).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"{\"a\": 2}\n");
        no_partials(&dir);
    }

    #[test]
    fn texto_com_nulo_nao_salva() {
        let dir = temp_dir("nulo");
        let path = write(&dir, "a.txt", b"x\n");
        let mut f = open(&path).unwrap();
        assert_eq!(f.save("a\0b\n", SaveMode::Overwrite), Err(SaveError::Nul));
        assert_eq!(std::fs::read(&path).unwrap(), b"x\n");
    }

    #[test]
    fn manter_copia_numera_sem_sobrescrever() {
        let dir = temp_dir("copia");
        let path = write(&dir, "nota.txt", b"v1\n");
        let mut f = open(&path).unwrap();
        let b1 = f.save("v2\n", SaveMode::KeepCopy).unwrap().unwrap();
        assert_eq!(b1, dir.join("nota (original).txt"));
        assert_eq!(std::fs::read(&b1).unwrap(), b"v1\n");
        assert_eq!(std::fs::read(&path).unwrap(), b"v2\n");
        // O original e a cópia não são mais o mesmo arquivo.
        assert_eq!(std::fs::metadata(&path).unwrap().nlink(), 1);
        let b2 = f.save("v3\n", SaveMode::KeepCopy).unwrap().unwrap();
        assert_eq!(b2, dir.join("nota (original 2).txt"));
        assert_eq!(std::fs::read(&b2).unwrap(), b"v2\n");
        assert_eq!(std::fs::read(&b1).unwrap(), b"v1\n");
        assert_eq!(std::fs::read(&path).unwrap(), b"v3\n");
        // Sem extensão.
        let mk = write(&dir, "Makefile", b"all:\n");
        let mut m = open(&mk).unwrap();
        let b = m.save("all: x\n", SaveMode::KeepCopy).unwrap().unwrap();
        assert_eq!(b, dir.join("Makefile (original)"));
        no_partials(&dir);
    }

    #[test]
    fn permissoes_e_etiquetas_sao_mantidas() {
        let dir = temp_dir("meta");
        let path = write(&dir, "s.sh", b"echo oi\n");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o750)).unwrap();
        let tags = vec!["Trabalho".to_string()];
        let has_xattr = crate::tags::write(&path, &tags).is_ok();
        let mut f = open(&path).unwrap();
        f.save("echo tchau\n", SaveMode::Overwrite).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o7777, 0o750);
        if has_xattr {
            assert_eq!(crate::tags::read(&path).unwrap(), tags);
        }
    }

    #[test]
    fn salvar_duas_vezes_seguidas() {
        // Depois de salvar, o retrato do arquivo é atualizado: o segundo
        // salvamento não pode acusar conflito.
        let dir = temp_dir("duas");
        let path = write(&dir, "a.md", b"# t\n");
        let mut f = open(&path).unwrap();
        f.save("# t1\n", SaveMode::Overwrite).unwrap();
        f.save("# t2\n", SaveMode::Overwrite).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"# t2\n");
    }

    fn has_setfacl() -> bool {
        std::process::Command::new("setfacl").arg("--version").output().is_ok_and(|o| o.status.success())
    }

    fn acl_text(path: &Path) -> String {
        let out = std::process::Command::new("getfacl").arg("-cp").arg(path).output().unwrap();
        String::from_utf8_lossy(&out.stdout).to_string()
    }

    #[test]
    fn acl_padrao_da_pasta_nao_vale_para_o_salvo() {
        if !has_setfacl() {
            return;
        }
        let dir = temp_dir("acl-pasta");
        let sub = dir.join("com_acl");
        std::fs::create_dir(&sub).unwrap();
        let ok = std::process::Command::new("setfacl").args(["-d", "-m", "u:nobody:rw"]).arg(&sub).status().unwrap();
        if !ok.success() {
            return; // disco sem ACL
        }
        // O arquivo chega à pasta sem ACL (movido de fora).
        let outside = write(&dir, "a.txt", b"x\n");
        let path = sub.join("a.txt");
        std::fs::rename(&outside, &path).unwrap();
        let before = acl_text(&path);
        assert!(!before.contains("nobody"));
        let mut f = open(&path).unwrap();
        f.save("y\n", SaveMode::Overwrite).unwrap();
        assert_eq!(acl_text(&path), before, "salvar mudou a ACL");
        // Com cópia do original (hardlink) também.
        f.save("z\n", SaveMode::KeepCopy).unwrap();
        assert_eq!(acl_text(&path), before);
    }

    #[test]
    fn acl_do_original_continua() {
        if !has_setfacl() {
            return;
        }
        let dir = temp_dir("acl-orig");
        let path = write(&dir, "a.txt", b"x\n");
        let ok = std::process::Command::new("setfacl").args(["-m", "u:nobody:r"]).arg(&path).status().unwrap();
        if !ok.success() {
            return;
        }
        let before = acl_text(&path);
        let mut f = open(&path).unwrap();
        f.save("y\n", SaveMode::Overwrite).unwrap();
        assert_eq!(acl_text(&path), before);
    }

    /// Um grupo do usuário que não é o principal (se houver).
    fn secondary_group() -> Option<u32> {
        // SAFETY: com tamanho 0 só informa quantos; depois preenche `groups`.
        let n = unsafe { libc::getgroups(0, std::ptr::null_mut()) };
        let mut groups = vec![0 as libc::gid_t; n.max(0) as usize];
        let n = unsafe { libc::getgroups(n, groups.as_mut_ptr()) };
        groups.truncate(n.max(0) as usize);
        let primary = unsafe { libc::getegid() };
        groups.into_iter().find(|g| *g != primary)
    }

    #[test]
    fn grupo_do_arquivo_continua() {
        let Some(gid) = secondary_group() else { return };
        let dir = temp_dir("grupo");
        let path = write(&dir, "g.sh", b"x\n");
        std::os::unix::fs::chown(&path, None, Some(gid)).unwrap();
        // setgid também: a troca de grupo não pode apagar esse bit.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o2750)).unwrap();
        let mut f = open(&path).unwrap();
        f.save("y\n", SaveMode::Overwrite).unwrap();
        let meta = std::fs::metadata(&path).unwrap();
        assert_eq!(meta.gid(), gid);
        assert_eq!(meta.mode() & 0o7777, 0o2750);
    }

    #[test]
    fn grupo_de_fora_e_bloqueado() {
        // SAFETY: getegid não falha nem recebe ponteiros.
        assert!(user_in_group(unsafe { libc::getegid() }));
        if let Some(gid) = secondary_group() {
            assert!(user_in_group(gid));
        }
        // SAFETY: geteuid não falha nem recebe ponteiros.
        if unsafe { libc::geteuid() } != 0 {
            // Um gid que o usuário não tem.
            let foreign = (60_000..65_000).find(|g| !user_in_group(*g)).unwrap();
            assert!(!user_in_group(foreign));
        }
        assert_eq!(
            Blocked::ForeignGroup.message(),
            "O arquivo é de um grupo do qual você não faz parte"
        );
    }

    #[test]
    fn sistemas_de_rede_e_fuse() {
        assert!(is_remote_fs_type(0x6573_5546)); // FUSE (gvfs)
        assert!(is_remote_fs_type(0x6969)); // NFS
        assert!(is_remote_fs_type(0xFF53_4D42)); // CIFS
        assert!(!is_remote_fs_type(0xEF53)); // ext4
        assert!(!is_remote_fs_type(0x0102_1994)); // tmpfs
        // A pasta de testes é local.
        let dir = temp_dir("local");
        assert!(!remote_or_fuse(&dir).unwrap());
    }

    #[test]
    fn hardlink_depois_de_aberto_nao_salva() {
        let dir = temp_dir("hard-depois");
        let path = write(&dir, "h.txt", b"x\n");
        let mut f = open(&path).unwrap();
        std::fs::hard_link(&path, dir.join("h2.txt")).unwrap();
        assert_eq!(f.save("y\n", SaveMode::Overwrite), Err(SaveError::HardLink));
        assert_eq!(std::fs::read(&path).unwrap(), b"x\n");
        assert_eq!(std::fs::read(dir.join("h2.txt")).unwrap(), b"x\n");
        no_partials(&dir);
    }

    #[test]
    fn nome_longo() {
        let dir = temp_dir("longo");
        // O maior nome que ainda comporta " (original 100)".
        let ok = format!("{}.txt", "n".repeat(NAME_MAX - BACKUP_SUFFIX_MAX - 4));
        let path = write(&dir, &ok, b"x\n");
        let mut f = open(&path).unwrap();
        f.save("y\n", SaveMode::Overwrite).unwrap();
        let b = f.save("z\n", SaveMode::KeepCopy).unwrap().unwrap();
        assert_eq!(std::fs::read(&b).unwrap(), b"y\n");
        // Um byte a mais: bloqueado na abertura.
        let long = format!("{}.txt", "m".repeat(NAME_MAX - BACKUP_SUFFIX_MAX - 3));
        let path = write(&dir, &long, b"x\n");
        assert_eq!(open(&path).unwrap_err(), Blocked::NameTooLong);
        no_partials(&dir);
    }

    #[test]
    fn utf16_e_utf32_com_bom_falam_da_codificacao() {
        let dir = temp_dir("utf16");
        for (name, bytes) in [
            ("le.txt", &b"\xFF\xFEa\x00\n\x00"[..]),
            ("be.txt", &b"\xFE\xFF\x00a\x00\n"[..]),
            ("u32.txt", &b"\x00\x00\xFE\xFF\x00\x00\x00a"[..]),
        ] {
            let path = write(&dir, name, bytes);
            assert_eq!(open(&path).unwrap_err(), Blocked::NotUtf8, "{name}");
        }
    }

    #[test]
    fn touch_sem_mudar_conteudo_salva() {
        let dir = temp_dir("touch");
        let path = write(&dir, "t.txt", b"x\n");
        let mut f = open(&path).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        let st = std::process::Command::new("touch").arg(&path).status().unwrap();
        assert!(st.success());
        f.save("y\n", SaveMode::Overwrite).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"y\n");
    }

    #[test]
    fn trocado_por_outro_arquivo_igual_e_conflito() {
        // Outro programa salvou "por cima" (novo arquivo, mesmo conteúdo):
        // não é mais o arquivo que foi aberto.
        let dir = temp_dir("trocado");
        let path = write(&dir, "a.txt", b"igual\n");
        let mut f = open(&path).unwrap();
        let other = write(&dir, "b.txt", b"igual\n");
        std::fs::rename(&other, &path).unwrap();
        assert_eq!(f.save("meu\n", SaveMode::Overwrite), Err(SaveError::Conflict));
        assert_eq!(std::fs::read(&path).unwrap(), b"igual\n");
    }

    #[test]
    fn nomes_sem_extensao_sem_diferenciar_maiusculas() {
        for ok in ["readme", "Readme", "README", "makefile", "MAKEFILE", "license", ".ENV"] {
            assert!(allowed_name(Path::new(ok)), "{ok}");
        }
        assert!(!allowed_name(Path::new("readme2")));
    }

    #[test]
    fn erro_de_arquivo_grande_demais_traduzido() {
        let msg = io_message(io::Error::from_raw_os_error(libc::EFBIG));
        assert_eq!(msg, "O arquivo passou do tamanho máximo permitido pelo sistema");
    }

    /// Falha no meio da gravação do temporário (como disco cheio): o
    /// original fica intacto e nada sobra. Muda um limite do processo
    /// inteiro, então roda à parte:
    /// `cargo test falha_no_meio -- --ignored --test-threads=1`
    #[test]
    #[ignore]
    fn falha_no_meio_da_gravacao() {
        let dir = temp_dir("meio");
        let path = write(&dir, "a.txt", b"original\n");
        let mut f = open(&path).unwrap();
        let big = "z".repeat(200_000);
        for mode in [SaveMode::Overwrite, SaveMode::KeepCopy] {
            // SAFETY: muda só o limite de tamanho de arquivo e o sinal que
            // ele dispara; os dois voltam ao que eram logo depois.
            let result = unsafe {
                libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
                let mut old: libc::rlimit = std::mem::zeroed();
                libc::getrlimit(libc::RLIMIT_FSIZE, &mut old);
                let limit = libc::rlimit { rlim_cur: 4096, rlim_max: old.rlim_max };
                libc::setrlimit(libc::RLIMIT_FSIZE, &limit);
                let r = f.save(&big, mode);
                libc::setrlimit(libc::RLIMIT_FSIZE, &old);
                r
            };
            assert!(matches!(result, Err(SaveError::Io(_))), "{result:?}");
            assert_eq!(std::fs::read(&path).unwrap(), b"original\n");
            let names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
            assert_eq!(names, vec![std::ffi::OsString::from("a.txt")], "sobrou arquivo");
        }
        // O mesmo arquivo aberto continua salvando depois da falha.
        f.save("novo\n", SaveMode::Overwrite).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"novo\n");
    }
}
