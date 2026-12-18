//! Comprimir (zip, tar, tar.gz, tar.bz2, tar.xz) e extrair (os mesmos e
//! .gz, .bz2, .xz), feitos pelo próprio Colunas, numa thread.
//!
//! - O .zip sai no formato padrão, com os nomes em UTF-8: acentos aparecem
//!   certos no Windows, no macOS e em qualquer descompactador.
//! - O arquivo é escrito primeiro com um nome provisório e só ganha o nome
//!   final quando está completo; se der erro ou for cancelado, o
//!   provisório é removido.
//! - O .tar guarda também o que o .zip não guarda: donos, nomes que não são
//!   UTF-8 e datas com segundos exatos.
//! - Extrair nunca escreve fora da pasta de destino (caminhos com ".." ou
//!   absolutos são ignorados) e nunca sobrescreve nada: tudo vai primeiro
//!   para uma pasta provisória, que depois ganha um nome livre.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::file_ops::TaskProgress;

const CHUNK: usize = 256 * 1024;

fn io_err(path: &Path, e: impl std::fmt::Display) -> String {
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.display().to_string());
    tr!("“{}”: {}", name, e)
}

/// Erro de "tarefa cancelada". Não pode ser `ErrorKind::Interrupted`: para
/// a biblioteca padrão (`io::copy`, usado também pelo `tar`), esse erro
/// quer dizer "tente de novo", e a extração cancelada ficaria girando para
/// sempre.
fn cancelled() -> io::Error {
    io::Error::other("cancelado")
}

/// Copia de `from` para `to` em pedaços, somando o andamento e parando se
/// a tarefa for cancelada.
fn copy_with_progress(from: &mut impl Read, to: &mut impl Write, t: &TaskProgress) -> io::Result<()> {
    let mut buf = vec![0u8; CHUNK];
    loop {
        if t.is_cancelled() {
            return Err(cancelled());
        }
        let n = from.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        to.write_all(&buf[..n])?;
        t.add_done(n as u64);
    }
}

// ----------------------------------------------------------------------
// Comprimir
// ----------------------------------------------------------------------

/// Data de modificação no formato do zip (que não aceita antes de 1980).
fn zip_time(meta: &fs::Metadata) -> Option<zip::DateTime> {
    let secs = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_secs() as i64;
    let dt = gtk::glib::DateTime::from_unix_local(secs).ok()?;
    zip::DateTime::from_date_and_time(
        dt.year().clamp(1980, 2107) as u16,
        dt.month() as u8,
        dt.day_of_month() as u8,
        dt.hour() as u8,
        dt.minute() as u8,
        dt.second() as u8,
    )
    .ok()
}

/// Soma o tamanho dos arquivos (para a barra de progresso).
fn total_size(path: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(path) else { return 0 };
    if meta.is_dir() {
        fs::read_dir(path)
            .map(|rd| rd.flatten().map(|e| total_size(&e.path())).sum())
            .unwrap_or(0)
    } else if meta.is_file() {
        meta.len()
    } else {
        0
    }
}

/// Quanto comprimir: mais rápido ou menor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Fast,
    Normal,
    Best,
}

/// Formatos que o Colunas cria, na ordem da janela "Comprimir". São só
/// formatos que ele também extrai sozinho, sem programas externos.
pub const WRITABLE: [Format; 5] = [Format::Zip, Format::TarGz, Format::TarXz, Format::TarBz2, Format::Tar];

/// Maior nome (em bytes, com a extensão) para um arquivo novo. O limite do
/// Linux é 255; a folga é do nome provisório (".nome-100.parcial") e do
/// número de um nome repetido.
pub const MAX_NAME: usize = 240;

/// O arquivo provisório em que se está escrevendo: (disco, número). Se ele
/// estiver dentro de uma das pastas comprimidas, fica de fora; senão, o
/// arquivo comprimido engoliria a si mesmo sem parar.
type OwnFile = (u64, u64);

/// A partir deste tamanho, o item entra no .zip no formato de 64 bits. O
/// limite do formato comum (4 GiB) vale também para o tamanho comprimido, e
/// o que não se comprime (vídeos, fotos) sai um pouco maior do que entrou.
const ZIP64_FROM: u64 = 4_000_000_000;

/// Comprime os itens `paths` (cada um entra pelo próprio nome) em
/// "`stem` + extensão", na pasta `dir`. Se o nome estiver ocupado quando
/// terminar, ganha um número ("fotos 2.tar.gz"): nunca troca um arquivo
/// existente nem perde o trabalho feito. Devolve o arquivo criado.
pub fn compress(
    paths: &[PathBuf],
    dir: &Path,
    stem: &str,
    format: Format,
    level: Level,
    t: &TaskProgress,
) -> Result<PathBuf, String> {
    let final_name = format!("{stem}{}", format.extension());
    let archive = dir.join(&final_name);

    // Itens de pastas diferentes (resultado de busca) podem ter o mesmo
    // nome. No .tar isso passaria sem erro, e ao extrair um apagaria o outro.
    let mut names = HashSet::new();
    for path in paths {
        let name = path.file_name().unwrap_or_default();
        if !names.insert(name) {
            return Err(tr!("Há mais de um item chamado “{}” na seleção.", name.to_string_lossy()));
        }
    }

    let total: u64 = paths.iter().map(|p| total_size(p)).sum();
    t.set_total(total);

    // Nome provisório, oculto, na mesma pasta (a troca de nome no fim é
    // instantânea). Sempre um arquivo novo: nunca abre um que já exista
    // nem segue um atalho deixado com esse nome.
    let mut created = None;
    for n in 1..=100 {
        let name = if n == 1 { format!(".{final_name}.parcial") } else { format!(".{final_name}-{n}.parcial") };
        let temp = dir.join(name);
        match fs::OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(file) => {
                created = Some((temp, file));
                break;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            // Sem permissão, disco cheio...: diz o motivo.
            Err(e) => return Err(io_err(&archive, e)),
        }
    }
    let Some((temp, file)) = created else {
        return Err(io_err(&archive, tr!("não foi possível criar o arquivo provisório")));
    };

    let result = write_archive(paths, file, &archive, format, level, t).and_then(|()| {
        for n in 1..=9999 {
            let target = if n == 1 { archive.clone() } else { dir.join(format!("{stem} {n}{}", format.extension())) };
            match crate::util::rename_noreplace(&temp, &target) {
                Ok(()) => return Ok(target),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(io_err(&target, e)),
            }
        }
        Err(io_err(&archive, tr!("não há um nome livre para o resultado")))
    });
    if result.is_err() {
        // Só o arquivo provisório que nós mesmos criamos.
        let _ = fs::remove_file(&temp);
    }
    result
}

/// Escreve o arquivo comprimido inteiro em `file` e o grava no disco.
fn write_archive(
    paths: &[PathBuf],
    file: File,
    archive: &Path,
    format: Format,
    level: Level,
    t: &TaskProgress,
) -> Result<(), String> {
    let err = |e: io::Error| io_err(archive, e);
    let meta = file.metadata().map_err(err)?;
    let own = (meta.dev(), meta.ino());
    let n = format.level(level);
    let out = io::BufWriter::with_capacity(CHUNK, file);
    // Cada camada é encerrada à mão: encerrar sozinha (no `drop`) esconderia
    // um erro de disco cheio no último pedaço.
    let mut out = match format {
        Format::Zip => {
            let mut zip = zip::ZipWriter::new(out);
            for path in paths {
                let entry = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                add_to_zip(&mut zip, path, &entry, own, n, t)?;
            }
            zip.finish().map_err(|e| zip_err(archive, e))?
        }
        Format::Tar => write_tar(paths, out, archive, own, t)?,
        Format::TarGz => {
            let encoder = flate2::write::GzEncoder::new(out, flate2::Compression::new(n));
            write_tar(paths, encoder, archive, own, t)?.finish().map_err(err)?
        }
        Format::TarBz2 => {
            let encoder = bzip2::write::BzEncoder::new(out, bzip2::Compression::new(n));
            write_tar(paths, encoder, archive, own, t)?.finish().map_err(err)?
        }
        Format::TarXz => {
            let stream = xz2::stream::Stream::new_easy_encoder(n, xz2::stream::Check::Crc64)
                .map_err(|e| io_err(archive, e))?;
            let encoder = xz2::write::XzEncoder::new_stream(out, stream);
            write_tar(paths, encoder, archive, own, t)?.finish().map_err(err)?
        }
        Format::Gz | Format::Bz2 | Format::Xz => return Err(io_err(archive, tr!("formato não reconhecido"))),
    };
    out.flush().map_err(err)?;
    out.get_ref().sync_all().map_err(err)
}

/// Itens de uma pasta, em ordem. Uma falha de leitura é um erro: um arquivo
/// comprimido sem parte do conteúdo não pode parecer completo.
fn children(path: &Path) -> Result<Vec<PathBuf>, String> {
    let mut out = fs::read_dir(path)
        .and_then(|rd| rd.map(|e| e.map(|e| e.path())).collect::<io::Result<Vec<_>>>())
        .map_err(|e| io_err(path, e))?;
    out.sort();
    Ok(out)
}

/// Erro ao escrever o .zip. Numa falha de disco, a biblioteca diz só
/// "i/o error"; o motivo (disco cheio...) está dentro.
fn zip_err(path: &Path, e: zip::result::ZipError) -> String {
    match e {
        zip::result::ZipError::Io(e) => io_err(path, e),
        e => io_err(path, e),
    }
}

fn add_to_zip<W: Write + io::Seek>(
    zip: &mut zip::ZipWriter<W>,
    path: &Path,
    entry: &str,
    own: OwnFile,
    level: u32,
    t: &TaskProgress,
) -> Result<(), String> {
    if t.is_cancelled() {
        return Err("cancelado".into());
    }
    let meta = fs::symlink_metadata(path).map_err(|e| io_err(path, e))?;
    if (meta.dev(), meta.ino()) == own {
        return Ok(());
    }
    let mut options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .compression_level(Some(level.into()))
        .unix_permissions(meta.permissions().mode() & 0o7777)
        .large_file(meta.len() >= ZIP64_FROM);
    if let Some(time) = zip_time(&meta) {
        options = options.last_modified_time(time);
    }

    if meta.file_type().is_symlink() {
        let target = fs::read_link(path).map_err(|e| io_err(path, e))?;
        zip.add_symlink(entry, target.to_string_lossy(), options).map_err(|e| zip_err(path, e))?;
    } else if meta.is_dir() {
        zip.add_directory(format!("{entry}/"), options).map_err(|e| zip_err(path, e))?;
        for child in children(path)? {
            let name = child.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            add_to_zip(zip, &child, &format!("{entry}/{name}"), own, level, t)?;
        }
    } else if meta.is_file() {
        t.set_current(entry);
        zip.start_file(entry, options).map_err(|e| zip_err(path, e))?;
        let mut file = File::open(path).map_err(|e| io_err(path, e))?;
        copy_with_progress(&mut file, zip, t).map_err(|e| io_err(path, e))?;
    }
    // Outros tipos (dispositivos, sockets) não vão para o zip.
    Ok(())
}

/// Escreve um .tar (formato GNU, que aceita nomes longos e arquivos de
/// qualquer tamanho) em `out` e devolve `out`, ainda por encerrar.
fn write_tar<W: Write>(paths: &[PathBuf], out: W, archive: &Path, own: OwnFile, t: &TaskProgress) -> Result<W, String> {
    let mut tar = tar::Builder::new(out);
    for path in paths {
        add_to_tar(&mut tar, path, Path::new(path.file_name().unwrap_or_default()), own, t)?;
    }
    tar.into_inner().map_err(|e| io_err(archive, e))
}

fn add_to_tar<W: Write>(
    tar: &mut tar::Builder<W>,
    path: &Path,
    entry: &Path,
    own: OwnFile,
    t: &TaskProgress,
) -> Result<(), String> {
    if t.is_cancelled() {
        return Err("cancelado".into());
    }
    let err = |e: io::Error| io_err(path, e);
    let meta = fs::symlink_metadata(path).map_err(err)?;
    if (meta.dev(), meta.ino()) == own {
        return Ok(());
    }
    if meta.file_type().is_symlink() {
        let target = fs::read_link(path).map_err(err)?;
        tar.append_link(&mut tar_header(&meta), entry, target).map_err(err)?;
    } else if meta.is_dir() {
        tar.append_data(&mut tar_header(&meta), entry, io::empty()).map_err(err)?;
        for child in children(path)? {
            add_to_tar(tar, &child, &entry.join(child.file_name().unwrap_or_default()), own, t)?;
        }
    } else if meta.is_file() {
        t.set_current(&entry.to_string_lossy());
        let file = File::open(path).map_err(err)?;
        // O tamanho vai escrito antes do conteúdo: vale o do arquivo aberto.
        let meta = file.metadata().map_err(err)?;
        let exact = ExactSize { inner: Counting { inner: file, t }, left: meta.len() };
        tar.append_data(&mut tar_header(&meta), entry, exact).map_err(err)?;
    }
    // Outros tipos (dispositivos, sockets) não vão para o tar.
    Ok(())
}

fn tar_header(meta: &fs::Metadata) -> tar::Header {
    let mut h = tar::Header::new_gnu();
    h.set_metadata_in_mode(meta, tar::HeaderMode::Complete);
    // Só as permissões (sem os bits do tipo, que têm campo próprio).
    h.set_mode(meta.mode() & 0o7777);
    // Datas antes de 1970 não cabem no cabeçalho.
    h.set_mtime(meta.mtime().max(0) as u64);
    h
}

/// Lê exatamente `left` bytes. No .tar o tamanho é escrito antes do
/// conteúdo; um byte a mais ou a menos estragaria tudo o que vem depois.
/// Um arquivo que cresce durante a leitura (um log) entra até o tamanho
/// que tinha; um que encolhe é um erro.
struct ExactSize<R> {
    inner: R,
    left: u64,
}

impl<R: Read> Read for ExactSize<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let max = buf.len().min(usize::try_from(self.left).unwrap_or(usize::MAX));
        if max == 0 {
            return Ok(0);
        }
        let n = self.inner.read(&mut buf[..max])?;
        if n == 0 {
            return Err(io::Error::other(tr!("o arquivo diminuiu enquanto era comprimido")));
        }
        self.left -= n as u64;
        Ok(n)
    }
}

// ----------------------------------------------------------------------
// Extrair
// ----------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Format {
    Zip,
    Tar,
    TarGz,
    TarBz2,
    TarXz,
    Gz,
    Bz2,
    Xz,
}

/// Extensões reconhecidas, das mais longas para as mais curtas.
const EXTENSIONS: &[(&str, Format)] = &[
    (".tar.gz", Format::TarGz),
    (".tar.bz2", Format::TarBz2),
    (".tar.xz", Format::TarXz),
    (".tgz", Format::TarGz),
    (".tbz2", Format::TarBz2),
    (".tbz", Format::TarBz2),
    (".txz", Format::TarXz),
    (".tar", Format::Tar),
    (".zip", Format::Zip),
    (".gz", Format::Gz),
    (".bz2", Format::Bz2),
    (".xz", Format::Xz),
];

/// Outros formatos comprimidos (extraídos com o Gerenciador de compactação).
const OTHER_EXTENSIONS: &[&str] = &[".7z", ".rar", ".tar.zst", ".zst", ".tar.lz", ".lz", ".lzma", ".cab", ".iso"];

impl Format {
    pub fn detect(path: &Path) -> Option<Format> {
        let name = path.file_name()?.to_string_lossy().to_lowercase();
        EXTENSIONS.iter().find(|(ext, _)| name.ends_with(ext) && name.len() > ext.len()).map(|(_, f)| *f)
    }

    /// Extensão dos arquivos que o Colunas cria, com o ponto.
    pub fn extension(self) -> &'static str {
        match self {
            Format::Zip => ".zip",
            Format::Tar => ".tar",
            Format::TarGz => ".tar.gz",
            Format::TarBz2 => ".tar.bz2",
            Format::TarXz => ".tar.xz",
            Format::Gz => ".gz",
            Format::Bz2 => ".bz2",
            Format::Xz => ".xz",
        }
    }

    /// O .tar puro só junta os itens, sem comprimir.
    pub fn has_level(self) -> bool {
        self != Format::Tar
    }

    /// Nível da biblioteca de compressão. "Normal" é o padrão de cada uma
    /// (no zip, o mesmo de sempre). No xz o máximo é 8, e não 9: o 9 ocupa
    /// quase 700 MB de memória (o 8, uns 370 MB) e só ajuda em arquivos
    /// com mais de 32 MB.
    fn level(self, level: Level) -> u32 {
        match level {
            Level::Fast => 1,
            Level::Normal => 6,
            Level::Best if matches!(self, Format::TarXz | Format::Xz) => 8,
            Level::Best => 9,
        }
    }
}

/// É um arquivo comprimido (que o Colunas ou o sistema sabe extrair)?
pub fn is_archive_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    Format::detect(Path::new(name)).is_some() || OTHER_EXTENSIONS.iter().any(|e| lower.ends_with(e) && lower.len() > e.len())
}

/// Nome sem a extensão de compressão: "fotos.tar.gz" → "fotos".
fn stem(path: &Path) -> OsString {
    let name = path.file_name().unwrap_or_default().as_bytes();
    for (ext, _) in EXTENSIONS {
        if name.len() > ext.len() && name[name.len() - ext.len()..].eq_ignore_ascii_case(ext.as_bytes()) {
            return OsStr::from_bytes(&name[..name.len() - ext.len()]).to_owned();
        }
    }
    OsStr::from_bytes(name).to_owned()
}

/// Primeiro nome livre: "fotos", "fotos 2", "fotos 3"... (o número fica
/// antes da extensão nos arquivos: "nota 2.txt"). O nome pode não ser UTF-8.
fn free_path(dir: &Path, name: &OsStr, is_dir: bool) -> PathBuf {
    let first = dir.join(name);
    if fs::symlink_metadata(&first).is_err() {
        return first;
    }
    let name = name.as_bytes();
    let (base, ext) = match name.iter().rposition(|b| *b == b'.') {
        Some(i) if !is_dir && i > 0 => name.split_at(i),
        _ => (name, &b""[..]),
    };
    (2..)
        .map(|n| dir.join(OsStr::from_bytes(&[base, format!(" {n}").as_bytes(), ext].concat())))
        .find(|p| fs::symlink_metadata(p).is_err())
        .expect("sempre há um nome livre")
}

/// Leitor que soma o andamento conforme o arquivo é lido.
struct Counting<'a, R> {
    inner: R,
    t: &'a TaskProgress<'a>,
}

impl<R: Read> Read for Counting<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.t.is_cancelled() {
            return Err(cancelled());
        }
        let n = self.inner.read(buf)?;
        self.t.add_done(n as u64);
        Ok(n)
    }
}

/// Extrai `archive` em `dest_dir` e devolve o item criado (a pasta com o
/// conteúdo, ou o próprio item quando o conteúdo é um só).
pub fn extract(archive: &Path, dest_dir: &Path, t: &TaskProgress) -> Result<PathBuf, String> {
    let format = Format::detect(archive).ok_or_else(|| io_err(archive, tr!("formato não reconhecido")))?;
    t.set_current(&archive.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default());

    // Pasta provisória oculta, ao lado do arquivo comprimido.
    let temp = (0..)
        .map(|n| dest_dir.join(format!(".colunas-extraindo-{}-{n}", std::process::id())))
        .find(|p| fs::symlink_metadata(p).is_err())
        .expect("nome provisório livre");
    fs::create_dir(&temp).map_err(|e| io_err(dest_dir, e))?;

    let result = extract_into(archive, format, &temp, None, t).and_then(|()| place(archive, &temp, dest_dir));
    if result.is_err() {
        // Só a pasta provisória que nós mesmos criamos (extração incompleta),
        // mesmo que já tenha pastas só de leitura dentro.
        crate::util::remove_own_tree(&temp);
    }
    result
}

/// Só os itens que `keep` aceita (pelo caminho dentro do arquivo); sem
/// `keep`, todos.
type Keep<'a> = Option<&'a dyn Fn(&Path) -> bool>;

fn extract_into(archive: &Path, format: Format, temp: &Path, keep: Keep, t: &TaskProgress) -> Result<(), String> {
    let file = File::open(archive).map_err(|e| io_err(archive, e))?;
    let size = file.metadata().map(|m| m.len()).unwrap_or(0);
    let reader = BufReader::new(file);
    let counted = Counting { inner: reader, t };
    match format {
        Format::Zip => extract_zip(archive, temp, keep, t),
        Format::Tar => {
            t.set_total(size);
            extract_tar(counted, archive, temp, keep, t)
        }
        Format::TarGz => {
            t.set_total(size);
            extract_tar(flate2::read::MultiGzDecoder::new(counted), archive, temp, keep, t)
        }
        Format::TarBz2 => {
            t.set_total(size);
            extract_tar(bzip2::read::MultiBzDecoder::new(counted), archive, temp, keep, t)
        }
        Format::TarXz => {
            t.set_total(size);
            extract_tar(xz2::read::XzDecoder::new_multi_decoder(counted), archive, temp, keep, t)
        }
        Format::Gz | Format::Bz2 | Format::Xz => {
            t.set_total(size);
            let out = temp.join(stem(archive));
            let mut writer = File::create(&out).map_err(|e| io_err(&out, e))?;
            let mut decoder: Box<dyn Read> = match format {
                Format::Gz => Box::new(flate2::read::MultiGzDecoder::new(counted)),
                Format::Bz2 => Box::new(bzip2::read::MultiBzDecoder::new(counted)),
                _ => Box::new(xz2::read::XzDecoder::new_multi_decoder(counted)),
            };
            // O andamento já é contado na leitura do arquivo comprimido.
            io::copy(&mut decoder, &mut writer).map_err(|e| io_err(archive, e))?;
            Ok(())
        }
    }
}

fn extract_tar(reader: impl Read, archive: &Path, temp: &Path, keep: Keep, t: &TaskProgress) -> Result<(), String> {
    let mut tar = tar::Archive::new(reader);
    tar.set_preserve_mtime(true);
    tar.set_preserve_permissions(true);
    // Nunca recria setuid/setgid/sticky: um arquivo baixado não deve virar
    // um programa que roda com os poderes de outro usuário.
    tar.set_mask(0o7000);
    // Só substitui dentro da pasta provisória (um .tar pode repetir o mesmo
    // arquivo; vale o último, como no tar do sistema).
    tar.set_overwrite(true);
    let damaged = |e: io::Error| {
        // Sem o caminho da pasta provisória na mensagem.
        let detail = e.to_string().replace(&format!("{}/", temp.display()), "");
        io_err(archive, tr!("o arquivo comprimido parece danificado ou incompleto ({})", detail))
    };
    let entries = tar.entries().map_err(damaged)?;
    // As pastas ficam para o fim (como no unpack do próprio crate tar): uma
    // pasta só de leitura criada logo no começo impediria de pôr os
    // arquivos dentro dela. As que faltarem são criadas pelos arquivos.
    let mut folders = Vec::new();
    for entry in entries {
        if t.is_cancelled() {
            return Err("cancelado".into());
        }
        let mut entry = entry.map_err(damaged)?;
        if let Some(keep) = keep {
            let rel = entry.path().ok().and_then(|p| tar_rel(&p));
            if !rel.is_some_and(|rel| keep(&rel)) {
                continue;
            }
        }
        if entry.header().entry_type() == tar::EntryType::Directory {
            folders.push(entry);
            continue;
        }
        // Arquivo repetido no .tar: o tar do sistema grava a repetição como
        // "atalho rígido para si mesmo", que não tem o que extrair ("a" e
        // "./a" são o mesmo arquivo).
        if entry.header().entry_type() == tar::EntryType::Link {
            let plain = |p: &Path| p.components().filter(|c| *c != Component::CurDir).collect::<PathBuf>();
            let own = entry.path().map(|p| plain(&p)).ok();
            let target = entry.link_name().ok().flatten().map(|p| plain(&p));
            if own.is_some() && own == target {
                continue;
            }
        }
        // unpack_in recusa caminhos que sairiam da pasta (".." ou absolutos).
        entry.unpack_in(temp).map_err(damaged)?;
    }
    // De dentro para fora ("a/b" antes de "a"), para que a permissão da
    // pasta de fora não impeça de ajustar as de dentro.
    folders.sort_by(|a, b| b.path_bytes().cmp(&a.path_bytes()));
    for mut folder in folders {
        if t.is_cancelled() {
            return Err("cancelado".into());
        }
        folder.unpack_in(temp).map_err(damaged)?;
    }
    check_rest(tar.into_inner()).map_err(damaged)
}

/// Lê o que sobra depois do fim do .tar. A soma de verificação do gzip (e
/// dos outros) só é conferida no fim dos dados comprimidos: sem chegar até
/// lá, um arquivo corrompido seria extraído como se estivesse certo.
fn check_rest(mut rest: impl Read) -> io::Result<()> {
    match io::copy(&mut rest, &mut io::sink()) {
        Ok(_) => Ok(()),
        // Bytes sobrando depois dos dados já conferidos (ou cortados depois
        // do fim do .tar) não mudam o que foi extraído.
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(()),
        Err(e) if ["invalid gzip header", "bzip2: bz2 header missing"].contains(&e.to_string().as_str()) => Ok(()),
        Err(e) => Err(e),
    }
}

/// Caminho de um item do .tar como a extração o põe: sem "/" no começo e sem
/// "."; com "..", fica de fora (como no `unpack_in`).
fn tar_rel(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::Normal(p) => out.push(p),
            Component::ParentDir => return None,
            Component::RootDir | Component::CurDir | Component::Prefix(_) => {}
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

/// Caminho de um item do .zip dentro da pasta de destino, já resolvido
/// ("a/../b" = "b"). `None`: caminho inseguro (absoluto ou que sai da pasta).
fn zip_rel<R: Read>(entry: &zip::read::ZipFile<'_, R>) -> Option<PathBuf> {
    let checked = entry.enclosed_name()?;
    // O `zip` do Debian e do Ubuntu grava os nomes em UTF-8 sem avisar, e
    // a biblioteca os lê como CP437 ("ação" viraria "a├º├úo"). Trocar só a
    // leitura dos acentos não muda as barras nem os "..", já conferidos.
    let path = std::str::from_utf8(entry.name_raw()).map(PathBuf::from).unwrap_or(checked);
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::Normal(p) => out.push(p),
            Component::ParentDir => {
                out.pop();
            }
            _ => {}
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

fn extract_zip(archive: &Path, temp: &Path, keep: Keep, t: &TaskProgress) -> Result<(), String> {
    let file = File::open(archive).map_err(|e| io_err(archive, e))?;
    let mut zip = zip::ZipArchive::new(BufReader::new(file)).map_err(|e| io_err(archive, e))?;
    let kept = |rel: &Option<PathBuf>| rel.as_deref().is_some_and(|rel| keep.is_none_or(|keep| keep(rel)));
    let total: u64 = (0..zip.len())
        .filter_map(|i| zip.by_index_raw(i).ok().filter(|f| kept(&zip_rel(f))).map(|f| f.size()))
        .sum();
    t.set_total(total);

    // Atalhos ficam para o fim: assim nenhum arquivo é escrito "através"
    // de um atalho que aponte para fora da pasta.
    let mut links: Vec<(PathBuf, String)> = Vec::new();
    let mut folders: Vec<(PathBuf, u32)> = Vec::new();
    for i in 0..zip.len() {
        if t.is_cancelled() {
            return Err("cancelado".into());
        }
        // Caminho inseguro ou item que não foi pedido: fica de fora (sem
        // abrir o conteúdo, que pode até pedir senha).
        let rel = zip_rel(&zip.by_index_raw(i).map_err(|e| io_err(archive, e))?);
        if !kept(&rel) {
            continue;
        }
        let Some(rel) = rel else { continue };
        let mut entry = zip.by_index(i).map_err(|e| io_err(archive, e))?;
        let out = temp.join(&rel);
        if entry.is_dir() {
            fs::create_dir_all(&out).map_err(|e| io_err(&out, e))?;
            // Modo 0: o programa que criou o .zip não guardou as permissões.
            if let Some(mode) = entry.unix_mode().map(|m| m & 0o777).filter(|m| *m != 0) {
                folders.push((out, mode));
            }
            continue;
        }
        if let Some(parent) = out.parent() {
            fs::create_dir_all(parent).map_err(|e| io_err(parent, e))?;
        }
        if entry.is_symlink() {
            let mut target = String::new();
            entry.read_to_string(&mut target).map_err(|e| io_err(&out, e))?;
            links.push((out, target));
            continue;
        }
        t.set_current(&rel.to_string_lossy());
        let mut writer = File::create(&out).map_err(|e| io_err(&out, e))?;
        copy_with_progress(&mut entry, &mut writer, t).map_err(|e| io_err(&out, e))?;
        if let Some(mode) = entry.unix_mode() {
            // Mantém as permissões, mas o dono sempre pode ler e escrever,
            // e nunca recria setuid/setgid/sticky.
            let _ = fs::set_permissions(&out, fs::Permissions::from_mode((mode & 0o777) | 0o600));
        }
        if let Some(time) = entry.last_modified().and_then(zip_to_system_time) {
            let _ = writer.set_modified(time);
        }
    }
    // Uma pasta fechada para os outros continua fechada. Só tira permissões,
    // nunca as do dono.
    for (out, mode) in folders {
        if let Ok(now) = fs::metadata(&out).map(|m| m.permissions().mode()) {
            let _ = fs::set_permissions(&out, fs::Permissions::from_mode(now & (mode | 0o7700)));
        }
    }
    for (out, target) in links {
        let _ = std::os::unix::fs::symlink(target, &out);
    }
    Ok(())
}

fn zip_to_system_time(dt: zip::DateTime) -> Option<SystemTime> {
    let local = gtk::glib::TimeZone::local();
    let g = gtk::glib::DateTime::new(
        &local,
        dt.year() as i32,
        dt.month() as i32,
        dt.day() as i32,
        dt.hour() as i32,
        dt.minute() as i32,
        dt.second() as f64,
    )
    .ok()?;
    let secs = g.to_unix();
    (secs >= 0).then(|| UNIX_EPOCH + Duration::from_secs(secs as u64))
}

/// Põe o resultado no lugar: um item só vai direto para a pasta; vários
/// vão para uma pasta com o nome do arquivo comprimido.
fn place(archive: &Path, temp: &Path, dest_dir: &Path) -> Result<PathBuf, String> {
    let entries: Vec<PathBuf> = fs::read_dir(temp)
        .map_err(|e| io_err(temp, e))?
        .flatten()
        .map(|e| e.path())
        .collect();
    match entries.as_slice() {
        [] => Err(io_err(archive, tr!("o arquivo comprimido está vazio"))),
        [only] => {
            let target = move_out(only, dest_dir)?;
            fs::remove_dir(temp).map_err(|e| io_err(temp, e))?;
            Ok(target)
        }
        _ => move_to_free_name(temp, dest_dir, &stem(archive), true),
    }
}

/// Move um item extraído para `dest_dir`, com o próprio nome (ou o
/// primeiro livre).
fn move_out(only: &Path, dest_dir: &Path) -> Result<PathBuf, String> {
    let name = only.file_name().unwrap_or_default();
    let meta = fs::symlink_metadata(only).ok();
    let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
    // O Linux só deixa mover uma pasta para outro lugar se o dono
    // puder escrever nela. Uma pasta só de leitura ganha a escrita só
    // durante o movimento e volta à permissão original depois.
    let locked = meta
        .filter(|m| m.is_dir() && m.permissions().mode() & 0o200 == 0)
        .map(|m| m.permissions().mode() & 0o7777);
    if let Some(mode) = locked {
        fs::set_permissions(only, fs::Permissions::from_mode(mode | 0o200)).map_err(|e| io_err(only, e))?;
    }
    let moved = move_to_free_name(only, dest_dir, name, is_dir);
    if let Some(mode) = locked {
        let now = moved.as_ref().map(PathBuf::as_path).unwrap_or(only);
        let _ = fs::set_permissions(now, fs::Permissions::from_mode(mode));
    }
    moved
}

/// Dá a `from` o primeiro nome livre em `dir` ("fotos", "fotos 2"...).
/// Nunca troca um item existente: se o nome for ocupado no último
/// instante, tenta o próximo.
fn move_to_free_name(from: &Path, dir: &Path, name: &OsStr, is_dir: bool) -> Result<PathBuf, String> {
    for _ in 0..100 {
        let target = free_path(dir, name, is_dir);
        match crate::util::rename_noreplace(from, &target) {
            Ok(()) => return Ok(target),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(io_err(&target, e)),
        }
    }
    Err(io_err(&dir.join(name), tr!("não há um nome livre para o resultado")))
}

// ----------------------------------------------------------------------
// Ver o conteúdo e extrair só alguns itens
// ----------------------------------------------------------------------

/// Tipo de um item do conteúdo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListedKind {
    File,
    Dir,
    Link,
}

/// Um item do conteúdo: caminho relativo (só partes normais, como a
/// extração o põe), tipo e tamanho descompactado.
#[derive(Clone, Debug, PartialEq)]
pub struct Listed {
    pub path: PathBuf,
    pub kind: ListedKind,
    pub size: u64,
}

/// Por que o conteúdo não é mostrado.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListError {
    /// Grande demais para ler sem pesar (ou demorou demais).
    TooBig,
    /// Itens demais.
    TooMany,
    /// Danificado ou incompleto.
    Damaged,
    /// Não é um formato que o Colunas lê sozinho.
    Unsupported,
}

/// Mais itens que isto: o conteúdo não é mostrado.
pub const LIST_MAX_ENTRIES: usize = 20_000;
/// Maior caminho de um item (em bytes).
pub const LIST_MAX_PATH: usize = 4096;
/// Soma dos caminhos de todos os itens (em bytes).
pub const LIST_MAX_NAMES: usize = 8 * 1024 * 1024;
/// Maior .tar.gz/.tar.bz2/.tar.xz cujo conteúdo é mostrado: para conferir,
/// ele é descompactado inteiro. (O .zip tem índice, e o .tar puro é lido
/// pulando o conteúdo: os dois valem em qualquer tamanho.)
pub const LIST_MAX_PACKED: u64 = 128 * 1024 * 1024;
/// Mais dados descompactados que isto (ao conferir um .tar comprimido):
/// grande demais.
const LIST_MAX_UNPACKED: u64 = 4 * 1024 * 1024 * 1024;

/// Formatos com conteúdo para ver (os de um arquivo só não têm).
pub fn is_browsable(format: Format) -> bool {
    matches!(format, Format::Zip | Format::Tar | Format::TarGz | Format::TarBz2 | Format::TarXz)
}

/// Lê o conteúdo de `archive`, conferindo tudo: os limites acima e, nos
/// .tar comprimidos, a soma de verificação (o arquivo é lido até o fim).
/// Roda no processo filho de `archive_browse`, com memória e CPU limitadas.
pub fn list(archive: &Path) -> Result<Vec<Listed>, ListError> {
    let format = Format::detect(archive).filter(|f| is_browsable(*f)).ok_or(ListError::Unsupported)?;
    let file = File::open(archive).map_err(|_| ListError::Damaged)?;
    let size = file.metadata().map_err(|_| ListError::Damaged)?.len();
    let mut out = Listing::default();
    match format {
        Format::Zip => {
            let mut zip = zip::ZipArchive::new(BufReader::new(file)).map_err(|_| ListError::Damaged)?;
            if zip.len() > LIST_MAX_ENTRIES {
                return Err(ListError::TooMany);
            }
            for i in 0..zip.len() {
                let entry = zip.by_index_raw(i).map_err(|_| ListError::Damaged)?;
                let kind = if entry.is_dir() {
                    ListedKind::Dir
                } else if entry.is_symlink() {
                    ListedKind::Link
                } else {
                    ListedKind::File
                };
                if let Some(path) = zip_rel(&entry) {
                    out.push(path, kind, entry.size())?;
                }
            }
        }
        Format::Tar => {
            let mut tar = tar::Archive::new(file);
            // Pula o conteúdo dos arquivos sem ler.
            let entries = tar.entries_with_seek().map_err(|_| ListError::Damaged)?;
            list_tar(entries, &mut out)?;
        }
        _ => {
            if size > LIST_MAX_PACKED {
                return Err(ListError::TooBig);
            }
            let reader = BufReader::new(file);
            let decoder: Box<dyn Read> = match format {
                Format::TarGz => Box::new(flate2::read::MultiGzDecoder::new(reader)),
                Format::TarBz2 => Box::new(bzip2::read::MultiBzDecoder::new(reader)),
                _ => Box::new(xz2::read::XzDecoder::new_multi_decoder(reader)),
            };
            let mut tar = tar::Archive::new(Capped { inner: decoder, left: LIST_MAX_UNPACKED });
            let entries = tar.entries().map_err(|e| list_err(&e))?;
            list_tar(entries, &mut out)?;
            check_rest(tar.into_inner()).map_err(|e| list_err(&e))?;
        }
    }
    Ok(out.items)
}

fn list_tar<R: Read>(entries: tar::Entries<'_, R>, out: &mut Listing) -> Result<(), ListError> {
    for entry in entries {
        let entry = entry.map_err(|e| list_err(&e))?;
        let kind = match entry.header().entry_type() {
            tar::EntryType::Directory => ListedKind::Dir,
            tar::EntryType::Symlink => ListedKind::Link,
            t if t.is_pax_global_extensions() => continue,
            _ => ListedKind::File,
        };
        let Some(path) = entry.path().ok().and_then(|p| tar_rel(&p)) else { continue };
        out.push(path, kind, entry.size())?;
    }
    Ok(())
}

/// Itens lidos até agora, com os limites.
#[derive(Default)]
struct Listing {
    items: Vec<Listed>,
    names: usize,
}

impl Listing {
    fn push(&mut self, path: PathBuf, kind: ListedKind, size: u64) -> Result<(), ListError> {
        let len = path.as_os_str().len();
        if len > LIST_MAX_PATH {
            return Err(ListError::Damaged);
        }
        self.names += len;
        if self.items.len() >= LIST_MAX_ENTRIES || self.names > LIST_MAX_NAMES {
            return Err(ListError::TooMany);
        }
        self.items.push(Listed { path, kind, size });
        Ok(())
    }
}

/// Marca do erro de "dados descompactados demais".
const OVER_CAP: &str = "colunas: dados descompactados demais";

fn list_err(e: &io::Error) -> ListError {
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(e);
    while let Some(err) = source {
        if err.to_string() == OVER_CAP {
            return ListError::TooBig;
        }
        source = err.source();
    }
    ListError::Damaged
}

/// Leitor que para com erro depois de `left` bytes (descompactação que não
/// acaba nunca).
struct Capped<R> {
    inner: R,
    left: u64,
}

impl<R: Read> Read for Capped<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n as u64 > self.left {
            return Err(io::Error::other(OVER_CAP));
        }
        self.left -= n as u64;
        Ok(n)
    }
}

/// Extrai só `items` (caminhos de dentro do arquivo, como `list` os dá) em
/// `dest_dir`. Cada item vai pelo próprio nome, com o que tem dentro (uma
/// pasta leva tudo o que está nela); um nome ocupado ganha um número. Nunca
/// sobrescreve nada. Devolve os itens criados.
pub fn extract_items(archive: &Path, items: &[PathBuf], dest_dir: &Path, t: &TaskProgress) -> Result<Vec<PathBuf>, String> {
    let format = Format::detect(archive)
        .filter(|f| is_browsable(*f))
        .ok_or_else(|| io_err(archive, tr!("formato não reconhecido")))?;
    // Só caminhos relativos simples; um item dentro de outro pedido já vem
    // com ele.
    let mut wanted: Vec<PathBuf> = items.iter().filter(|p| tar_rel(p).as_ref() == Some(*p)).cloned().collect();
    wanted.sort();
    wanted.dedup();
    let wanted: Vec<PathBuf> =
        wanted.iter().filter(|p| !wanted.iter().any(|q| q != *p && p.starts_with(q))).cloned().collect();
    if wanted.is_empty() {
        return Ok(Vec::new());
    }
    t.set_current(&archive.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default());

    let temp = (0..)
        .map(|n| dest_dir.join(format!(".colunas-extraindo-{}-{n}", std::process::id())))
        .find(|p| fs::symlink_metadata(p).is_err())
        .expect("nome provisório livre");
    fs::create_dir(&temp).map_err(|e| io_err(dest_dir, e))?;

    let keep = |rel: &Path| wanted.iter().any(|w| rel.starts_with(w));
    let result = extract_into(archive, format, &temp, Some(&keep), t).and_then(|()| {
        let mut made = Vec::new();
        for item in &wanted {
            let from = temp.join(item);
            if fs::symlink_metadata(&from).is_err() {
                let name = item.file_name().unwrap_or_default().to_string_lossy();
                return Err(io_err(archive, tr!("“{}” não está no arquivo comprimido", name)));
            }
            // A pasta de cima pode ser só de leitura (veio assim no arquivo);
            // ela é provisória e vai ser apagada.
            if let Some(parent) = from.parent().filter(|p| *p != temp) {
                let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
            }
            made.push(move_out(&from, dest_dir)?);
        }
        Ok(made)
    });
    // O que sobrou (pastas de cima dos itens, ou tudo, se deu erro).
    crate::util::remove_own_tree(&temp);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("colunas-teste-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn zip_ida_e_volta_com_acentos() {
        let base = temp_dir("zip");
        let src = base.join("Fotos ação");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("relatório ç.txt"), "olá mundo").unwrap();
        fs::write(src.join("sub/b.bin"), vec![7u8; 300_000]).unwrap();
        let archive = base.join("Fotos ação.zip");
        TaskProgress::for_test(|t| compress(&[src.clone()], &base, "Fotos ação", Format::Zip, Level::Normal, t)).unwrap();
        // Não sobrou o provisório.
        assert!(!base.join(".Fotos ação.zip.parcial").exists());

        // Os nomes estão em UTF-8 de verdade (não em cp437).
        let mut z = zip::ZipArchive::new(File::open(&archive).unwrap()).unwrap();
        let names: Vec<String> = z.file_names().map(str::to_string).collect();
        assert!(names.contains(&"Fotos ação/relatório ç.txt".to_string()), "{names:?}");

        // Extrair: o conteúdo é uma pasta só, que vai direto (com nome livre).
        let out = TaskProgress::for_test(|t| extract(&archive, &base, t)).unwrap();
        assert_eq!(out, base.join("Fotos ação 2"));
        assert_eq!(fs::read_to_string(out.join("relatório ç.txt")).unwrap(), "olá mundo");
        assert_eq!(fs::read(out.join("sub/b.bin")).unwrap().len(), 300_000);
        let _ = fs::remove_dir_all(&base);
    }

    /// Um atalho com o nome do provisório do zip, apontando para outro
    /// arquivo: comprimir não pode escrever nele.
    #[test]
    fn zip_ignora_atalho_no_nome_provisorio() {
        let base = temp_dir("zip-atalho");
        fs::write(base.join("nota.txt"), "oi").unwrap();
        fs::write(base.join("vitima.txt"), "não pode mudar").unwrap();
        std::os::unix::fs::symlink(base.join("vitima.txt"), base.join(".nota.zip.parcial")).unwrap();
        let archive = base.join("nota.zip");
        TaskProgress::for_test(|t| compress(&[base.join("nota.txt")], &base, "nota", Format::Zip, Level::Normal, t)).unwrap();
        assert_eq!(fs::read_to_string(base.join("vitima.txt")).unwrap(), "não pode mudar");
        let z = zip::ZipArchive::new(File::open(&archive).unwrap()).unwrap();
        assert_eq!(z.file_names().collect::<Vec<_>>(), vec!["nota.txt"]);
        let _ = fs::remove_dir_all(&base);
    }

    fn names_in(dir: &Path) -> Vec<String> {
        let mut v: Vec<_> =
            fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
        v.sort();
        v
    }

    /// Todos os formatos e níveis: o que se extrai é igual ao que entrou
    /// (conteúdo, nomes longos e com acento, permissões, data, atalhos e
    /// pastas vazias), sem sobrar provisório. Os programas do sistema, se
    /// instalados, também precisam aceitar o arquivo.
    #[test]
    fn comprimir_ida_e_volta_em_todos_os_formatos() {
        let long = format!("{}.txt", "nome longo ".repeat(18).trim());
        for format in WRITABLE {
            for level in [Level::Fast, Level::Normal, Level::Best] {
                let base = temp_dir(&format!("ida-volta{}-{level:?}", format.extension()));
                let src = base.join("Fotos ação");
                fs::create_dir_all(src.join("sub/vazia")).unwrap();
                fs::write(src.join("olá ç.txt"), "olá mundo").unwrap();
                fs::write(src.join("vazio"), "").unwrap();
                fs::write(src.join("sub/ruido.bin"), noise(700_001)).unwrap();
                fs::write(src.join("sub").join(&long), "longo").unwrap();
                fs::write(src.join("script.sh"), "#!/bin/sh").unwrap();
                fs::set_permissions(src.join("script.sh"), fs::Permissions::from_mode(0o750)).unwrap();
                let date = UNIX_EPOCH + Duration::from_secs(1_000_000_000);
                File::options().write(true).open(src.join("vazio")).unwrap().set_modified(date).unwrap();
                std::os::unix::fs::symlink("olá ç.txt", src.join("atalho")).unwrap();
                std::os::unix::fs::symlink("nao-existe", src.join("quebrado")).unwrap();

                let archive =
                    TaskProgress::for_test(|t| compress(&[src.clone()], &base, "pacote", format, level, t)).unwrap();
                assert_eq!(archive, base.join(format!("pacote{}", format.extension())));
                assert_eq!(Format::detect(&archive), Some(format));
                assert_eq!(names_in(&base).len(), 2, "sobrou provisório: {:?}", names_in(&base));

                let check = |program: &str, args: &[&str]| {
                    if gtk::glib::find_program_in_path(program).is_none() {
                        return;
                    }
                    let out = std::process::Command::new(program).args(args).arg(&archive).output().unwrap();
                    assert!(out.status.success(), "{program} {archive:?}: {}", String::from_utf8_lossy(&out.stderr));
                };
                if format == Format::Zip {
                    check("unzip", &["-tq"]);
                } else {
                    check("tar", &["-tf"]);
                }
                check("7z", &["t"]);

                let out = base.join("saida");
                fs::create_dir(&out).unwrap();
                let root = TaskProgress::for_test(|t| extract(&archive, &out, t)).unwrap();
                assert_eq!(root, out.join("Fotos ação"));
                assert_eq!(names_in(&root), names_in(&src));
                assert_eq!(names_in(&root.join("sub")), names_in(&src.join("sub")));
                for f in ["olá ç.txt", "vazio", "sub/ruido.bin", "script.sh"] {
                    assert_eq!(fs::read(root.join(f)).unwrap(), fs::read(src.join(f)).unwrap(), "{format:?} {f}");
                }
                assert_eq!(fs::read_to_string(root.join("sub").join(&long)).unwrap(), "longo");
                assert!(root.join("sub/vazia").is_dir());
                assert_eq!(mode_of(&root.join("script.sh")), 0o750);
                assert_eq!(fs::metadata(root.join("vazio")).unwrap().modified().unwrap(), date);
                assert_eq!(fs::read_link(root.join("atalho")).unwrap(), Path::new("olá ç.txt"));
                assert_eq!(fs::read_link(root.join("quebrado")).unwrap(), Path::new("nao-existe"));
                let _ = fs::remove_dir_all(&base);
            }
        }
    }

    /// O andamento chega exatamente a 100% em todos os formatos.
    #[test]
    fn comprimir_soma_o_andamento_certo() {
        use std::sync::atomic::Ordering;
        let base = temp_dir("andamento");
        fs::write(base.join("a.bin"), noise(600_000)).unwrap();
        for format in WRITABLE {
            let p = crate::jobs::Progress::default();
            let c = gtk::gio::Cancellable::new();
            TaskProgress::for_test_with(&p, &c, |t| compress(&[base.join("a.bin")], &base, "x", format, Level::Fast, t))
                .unwrap();
            assert_eq!(p.total.load(Ordering::Relaxed), 600_000);
            assert_eq!(p.done.load(Ordering::Relaxed), 600_000, "{format:?}");
        }
        let _ = fs::remove_dir_all(&base);
    }

    /// Nome ocupado na hora de terminar (ex.: duas compressões iguais na
    /// fila): nada é trocado, e o novo ganha um número antes da extensão.
    #[test]
    fn comprimir_nunca_substitui() {
        let base = temp_dir("ocupado");
        fs::write(base.join("a.txt"), "a").unwrap();
        for format in WRITABLE {
            let ext = format.extension();
            let existing = base.join(format!("a.txt{ext}"));
            fs::write(&existing, "não pode mudar").unwrap();
            let made =
                TaskProgress::for_test(|t| compress(&[base.join("a.txt")], &base, "a.txt", format, Level::Normal, t))
                    .unwrap();
            assert_eq!(made, base.join(format!("a.txt 2{ext}")));
            assert_eq!(fs::read_to_string(&existing).unwrap(), "não pode mudar");
        }
        let _ = fs::remove_dir_all(&base);
    }

    /// Dois itens com o mesmo nome, de pastas diferentes: no .tar, um
    /// apagaria o outro ao extrair. É recusado antes de criar algo.
    #[test]
    fn comprimir_recusa_nomes_repetidos() {
        let base = temp_dir("repetidos");
        for d in ["um", "dois"] {
            fs::create_dir(base.join(d)).unwrap();
            fs::write(base.join(d).join("a.txt"), d).unwrap();
        }
        let paths = [base.join("um/a.txt"), base.join("dois/a.txt")];
        for format in WRITABLE {
            let r = TaskProgress::for_test(|t| compress(&paths, &base, "x", format, Level::Normal, t));
            assert!(r.unwrap_err().contains("a.txt"));
            assert_eq!(names_in(&base), ["dois", "um"]);
        }
        let _ = fs::remove_dir_all(&base);
    }

    /// Comprimir uma pasta para dentro dela mesma (possível a partir da
    /// busca): o arquivo em criação fica de fora, em vez de engolir a si
    /// mesmo até encher o disco.
    #[test]
    fn comprimir_nao_engole_o_proprio_arquivo() {
        let base = temp_dir("dentro");
        let src = base.join("pasta");
        fs::create_dir(&src).unwrap();
        fs::write(src.join("a.bin"), noise(1_000_000)).unwrap();
        for format in WRITABLE {
            let made = TaskProgress::for_test(|t| compress(&[src.clone()], &src, "x", format, Level::Fast, t)).unwrap();
            let out = base.join("saida");
            fs::create_dir(&out).unwrap();
            let root = TaskProgress::for_test(|t| extract(&made, &out, t)).unwrap();
            assert_eq!(names_in(&root), ["a.bin"], "{format:?}");
            fs::remove_file(made).unwrap();
            fs::remove_dir_all(out).unwrap();
        }
        let _ = fs::remove_dir_all(&base);
    }

    /// No .tar, o tamanho vem antes do conteúdo: um arquivo que cresce entra
    /// até o tamanho que tinha, e um que encolhe é um erro.
    #[test]
    fn tamanho_exato_no_tar() {
        let read = |data: &[u8], left: u64| {
            let mut out = Vec::new();
            ExactSize { inner: data, left }.read_to_end(&mut out).map(|_| out)
        };
        assert_eq!(read(b"abc", 3).unwrap(), b"abc");
        assert_eq!(read(b"abcdef", 3).unwrap(), b"abc");
        assert_eq!(read(b"", 0).unwrap(), b"");
        assert!(read(b"ab", 3).is_err());
    }

    /// Nomes que não são UTF-8 voltam iguais, byte a byte, nos .tar.
    #[test]
    fn tar_guarda_nome_que_nao_e_utf8() {
        use std::os::unix::ffi::OsStrExt;
        let base = temp_dir("nao-utf8");
        let name = std::ffi::OsStr::from_bytes(b"a\xe7\xe3o.txt");
        let src = base.join("pasta");
        fs::create_dir(&src).unwrap();
        if fs::write(src.join(name), "oi").is_ok() {
            let made =
                TaskProgress::for_test(|t| compress(&[src.clone()], &base, "x", Format::TarGz, Level::Normal, t))
                    .unwrap();
            let out = base.join("saida");
            fs::create_dir(&out).unwrap();
            let root = TaskProgress::for_test(|t| extract(&made, &out, t)).unwrap();
            assert_eq!(fs::read(root.join(name)).unwrap(), b"oi");
        }
        let _ = fs::remove_dir_all(&base);
    }

    /// Erros (item que não dá para ler, pasta que não existe) não deixam
    /// nada para trás.
    #[test]
    fn comprimir_com_erro_nao_deixa_nada() {
        let base = temp_dir("comprimir-erro");
        fs::write(base.join("a.txt"), "a").unwrap();
        let paths = [base.join("a.txt"), base.join("sumiu.txt")];
        for format in WRITABLE {
            let r = TaskProgress::for_test(|t| compress(&paths, &base, "x", format, Level::Normal, t));
            assert!(r.unwrap_err().contains("sumiu.txt"));
            assert_eq!(names_in(&base), ["a.txt"], "{format:?}");
            let nowhere = base.join("nao-existe");
            assert!(TaskProgress::for_test(|t| compress(&paths[..1], &nowhere, "x", format, Level::Normal, t)).is_err());
        }
        let _ = fs::remove_dir_all(&base);
    }

    /// Disco cheio em qualquer ponto, até no encerramento do arquivo: é um
    /// erro, nunca um arquivo cortado que parece completo.
    #[test]
    fn comprimir_com_disco_cheio_e_erro() {
        let Ok(full) = File::options().write(true).open("/dev/full") else { return };
        let base = temp_dir("disco-cheio");
        fs::write(base.join("pequeno.txt"), "a").unwrap();
        fs::write(base.join("grande.bin"), noise(1_000_000)).unwrap();
        for format in WRITABLE {
            for name in ["pequeno.txt", "grande.bin"] {
                let r = TaskProgress::for_test(|t| {
                    let out = full.try_clone().unwrap();
                    write_archive(&[base.join(name)], out, &base.join("x"), format, Level::Normal, t)
                });
                let e = r.unwrap_err();
                assert!(e.contains("os error 28"), "{format:?} {name}: {e}");
            }
        }
        let _ = fs::remove_dir_all(&base);
    }

    /// Cancelar (antes de começar ou no meio) termina logo e não deixa o
    /// provisório.
    #[test]
    fn cancelar_compressao_termina_e_nao_deixa_nada() {
        use gtk::prelude::*;
        use std::sync::atomic::Ordering;
        use std::sync::{mpsc, Arc};
        use std::time::Instant;
        for format in WRITABLE {
            for no_meio in [false, true] {
                let base = temp_dir(&format!("cancelar-comprimir{}", format.extension()));
                fs::write(base.join("a.bin"), noise(4 * 1024 * 1024)).unwrap();
                let p = Arc::new(crate::jobs::Progress::default());
                let c = gtk::gio::Cancellable::new();
                if no_meio {
                    p.paused.store(true, Ordering::Relaxed);
                } else {
                    c.cancel();
                }
                let (tx, rx) = mpsc::channel();
                let (p2, c2, b2) = (p.clone(), c.clone(), base.clone());
                std::thread::spawn(move || {
                    let r = TaskProgress::for_test_with(&p2, &c2, |t| {
                        compress(&[b2.join("a.bin")], &b2, "x", format, Level::Best, t)
                    });
                    let _ = tx.send(r);
                });
                if no_meio {
                    let start = Instant::now();
                    while p.done.load(Ordering::Relaxed) == 0 {
                        assert!(start.elapsed() < Duration::from_secs(10), "{format:?}: não começou");
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    c.cancel();
                }
                let r = rx.recv_timeout(Duration::from_secs(20)).unwrap_or_else(|_| panic!("{format:?}: travou"));
                assert!(r.is_err(), "{format:?}");
                assert_eq!(names_in(&base), ["a.bin"], "{format:?}");
                let _ = fs::remove_dir_all(&base);
            }
        }
    }

    #[test]
    fn tar_gz_varios_itens_vao_para_pasta() {
        let base = temp_dir("targz");
        let archive = base.join("pacote.tar.gz");
        {
            let gz = flate2::write::GzEncoder::new(File::create(&archive).unwrap(), flate2::Compression::default());
            let mut b = tar::Builder::new(gz);
            for (name, body) in [("a.txt", "A"), ("pasta/b.txt", "B")] {
                let mut h = tar::Header::new_gnu();
                h.set_size(body.len() as u64);
                h.set_mode(0o644);
                h.set_cksum();
                b.append_data(&mut h, name, body.as_bytes()).unwrap();
            }
            b.into_inner().unwrap().finish().unwrap();
        }
        let out = TaskProgress::for_test(|t| extract(&archive, &base, t)).unwrap();
        assert_eq!(out, base.join("pacote"));
        assert_eq!(fs::read_to_string(out.join("pasta/b.txt")).unwrap(), "B");
        // Não sobrou pasta provisória.
        let hidden = fs::read_dir(&base).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with('.')).count();
        assert_eq!(hidden, 0);
        let _ = fs::remove_dir_all(&base);
    }

    /// Bytes que não se comprimem (o arquivo comprimido fica grande e é
    /// lido em muitos pedaços).
    fn noise(len: usize) -> Vec<u8> {
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        (0..len)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as u8
            })
            .collect()
    }

    /// Cria "dados.<ext>" com um arquivo de 2 MB dentro.
    fn make_archive(base: &Path, ext: &str) -> PathBuf {
        let archive = base.join(format!("dados.{ext}"));
        let body = noise(2 * 1024 * 1024);
        let file = File::create(&archive).unwrap();
        let tar_into = |w: Box<dyn Write>| {
            let mut b = tar::Builder::new(w);
            let mut h = tar::Header::new_gnu();
            h.set_size(body.len() as u64);
            h.set_mode(0o644);
            h.set_cksum();
            b.append_data(&mut h, "x.bin", &body[..]).unwrap();
            b.into_inner().unwrap().flush().unwrap();
        };
        match ext {
            "tar" => tar_into(Box::new(file)),
            "tar.gz" => tar_into(Box::new(flate2::write::GzEncoder::new(file, flate2::Compression::fast()))),
            "tar.bz2" => tar_into(Box::new(bzip2::write::BzEncoder::new(file, bzip2::Compression::fast()))),
            "tar.xz" => tar_into(Box::new(xz2::write::XzEncoder::new(file, 0))),
            "gz" => flate2::write::GzEncoder::new(file, flate2::Compression::fast()).write_all(&body).unwrap(),
            "bz2" => bzip2::write::BzEncoder::new(file, bzip2::Compression::fast()).write_all(&body).unwrap(),
            "xz" => xz2::write::XzEncoder::new(file, 0).write_all(&body).unwrap(),
            "zip" => {
                let mut z = zip::ZipWriter::new(file);
                z.start_file("x.bin", zip::write::SimpleFileOptions::default()).unwrap();
                z.write_all(&body).unwrap();
                z.finish().unwrap();
            }
            _ => unreachable!(),
        }
        archive
    }

    fn mode_of(p: &Path) -> u32 {
        fs::symlink_metadata(p).unwrap().permissions().mode() & 0o7777
    }

    /// Monta um .tar com as entradas na ordem dada: (caminho, modo, conteúdo);
    /// conteúdo `None` = pasta.
    fn make_tar(path: &Path, entries: &[(&str, u32, Option<&[u8]>)]) {
        let mut b = tar::Builder::new(File::create(path).unwrap());
        for (name, mode, body) in entries {
            let mut h = tar::Header::new_gnu();
            h.set_mode(*mode);
            h.set_mtime(1_000_000_000);
            match body {
                Some(data) => {
                    h.set_entry_type(tar::EntryType::Regular);
                    h.set_size(data.len() as u64);
                    h.set_cksum();
                    b.append_data(&mut h, name, *data).unwrap();
                }
                None => {
                    h.set_entry_type(tar::EntryType::Directory);
                    h.set_size(0);
                    h.set_cksum();
                    b.append_data(&mut h, name, io::empty()).unwrap();
                }
            }
        }
        b.into_inner().unwrap().flush().unwrap();
    }

    fn leftovers(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.starts_with(".colunas-extraindo"))
            .collect()
    }

    /// O bug: um .tar com uma pasta só de leitura (0555) falhava com "parece
    /// danificado", porque a pasta era criada trancada antes dos arquivos.
    /// E setuid/setgid/sticky eram recriados. Agora extrai tudo, a pasta
    /// fica 0555 no fim, as permissões normais ficam
    /// como estão e os bits especiais somem.
    #[test]
    fn tar_com_pasta_so_de_leitura_e_sem_setuid() {
        let base = temp_dir("tar-ro");
        let out = base.join("saida");
        fs::create_dir(&out).unwrap();
        let archive = base.join("ro.tar");
        make_tar(
            &archive,
            &[
                ("ro/", 0o555, None),
                ("ro/sub/", 0o555, None),
                ("ro/a.txt", 0o644, Some(b"oi")),
                ("ro/roda", 0o4755, Some(b"#!/bin/sh\n")),
                ("ro/grupo", 0o2755, Some(b"g")),
                ("ro/fixo", 0o1777, Some(b"t")),
                ("ro/script", 0o755, Some(b"s")),
                ("ro/sub/b.txt", 0o600, Some(b"dentro")),
            ],
        );
        let result = TaskProgress::for_test(|t| extract(&archive, &out, t));
        let root = out.join("ro");
        assert_eq!(result, Ok(root.clone()));
        assert_eq!(mode_of(&root), 0o555);
        assert_eq!(mode_of(&root.join("sub")), 0o555);
        assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"oi");
        assert_eq!(fs::read(root.join("sub/b.txt")).unwrap(), b"dentro");
        assert_eq!(mode_of(&root.join("a.txt")), 0o644);
        assert_eq!(mode_of(&root.join("sub/b.txt")), 0o600);
        assert_eq!(mode_of(&root.join("script")), 0o755);
        assert_eq!(mode_of(&root.join("roda")), 0o755);
        assert_eq!(mode_of(&root.join("grupo")), 0o755);
        assert_eq!(mode_of(&root.join("fixo")), 0o777);
        assert!(leftovers(&out).is_empty());
        crate::util::remove_own_tree(&base);
        assert!(!base.exists());
    }

    /// Vários itens no topo, um deles pasta só de leitura: vão juntos
    /// numa pasta com o nome do arquivo, sem erro.
    #[test]
    fn tar_com_varios_itens_e_pasta_so_de_leitura() {
        let base = temp_dir("tar-ro-varios");
        let archive = base.join("pacote.tar");
        make_tar(&archive, &[("ro/", 0o555, None), ("ro/a", 0o644, Some(b"a")), ("solto.txt", 0o644, Some(b"s"))]);
        let result = TaskProgress::for_test(|t| extract(&archive, &base, t));
        let root = base.join("pacote");
        assert_eq!(result, Ok(root.clone()));
        assert_eq!(mode_of(&root.join("ro")), 0o555);
        assert_eq!(fs::read(root.join("ro/a")).unwrap(), b"a");
        assert_eq!(fs::read(root.join("solto.txt")).unwrap(), b"s");
        assert!(leftovers(&base).is_empty());
        crate::util::remove_own_tree(&base);
    }

    /// Uma extração que falha depois de já ter criado uma pasta só de
    /// leitura com arquivos dentro não deixa a pasta provisória para trás.
    #[test]
    fn extracao_que_falha_com_pasta_so_de_leitura_nao_deixa_nada() {
        let base = temp_dir("tar-ro-falha");
        let out = base.join("saida");
        fs::create_dir(&out).unwrap();
        let archive = base.join("ruim.tar");
        // "a" é arquivo e depois pasta: a pasta "a" falha no fim, quando
        // "z" (0555, com um arquivo dentro) já foi trancada.
        make_tar(
            &archive,
            &[("a", 0o644, Some(b"a")), ("z/", 0o555, None), ("z/f", 0o644, Some(b"f")), ("a/", 0o755, None)],
        );
        let result = TaskProgress::for_test(|t| extract(&archive, &out, t));
        assert!(result.is_err(), "{result:?}");
        assert_eq!(fs::read_dir(&out).unwrap().count(), 0, "sobrou algo: {:?}", leftovers(&out));
        crate::util::remove_own_tree(&base);
    }

    /// Um .zip com setuid no índice não recria o setuid; as permissões
    /// normais continuam como estão.
    #[test]
    fn zip_nao_recria_setuid() {
        let base = temp_dir("zip-suid");
        let archive = base.join("p.zip");
        {
            let mut z = zip::ZipWriter::new(File::create(&archive).unwrap());
            let o = zip::write::SimpleFileOptions::default();
            z.add_directory("p/", o.unix_permissions(0o755)).unwrap();
            z.start_file("p/roda", o.unix_permissions(0o755)).unwrap();
            z.write_all(b"r").unwrap();
            z.start_file("p/texto", o.unix_permissions(0o640)).unwrap();
            z.write_all(b"t").unwrap();
            z.finish().unwrap();
        }
        // Forja o setuid em "p/roda" direto no índice central (atributos
        // externos, bytes 38..42 de cada entrada; o modo fica nos 16 de cima).
        let mut bytes = fs::read(&archive).unwrap();
        let mut i = 0;
        let mut forged = 0;
        while i + 46 <= bytes.len() {
            if bytes[i..i + 4] == [0x50, 0x4b, 0x01, 0x02] {
                let name_len = u16::from_le_bytes([bytes[i + 28], bytes[i + 29]]) as usize;
                if &bytes[i + 46..i + 46 + name_len] == b"p/roda" {
                    let mut attr = u32::from_le_bytes(bytes[i + 38..i + 42].try_into().unwrap());
                    attr |= 0o6000 << 16;
                    bytes[i + 38..i + 42].copy_from_slice(&attr.to_le_bytes());
                    forged += 1;
                }
            }
            i += 1;
        }
        assert_eq!(forged, 1);
        fs::write(&archive, &bytes).unwrap();
        let mut z = zip::ZipArchive::new(File::open(&archive).unwrap()).unwrap();
        assert_eq!(z.by_name("p/roda").unwrap().unix_mode().unwrap() & 0o7777, 0o6755, "forja não pegou");
        drop(z);

        let result = TaskProgress::for_test(|t| extract(&archive, &base, t));
        let root = base.join("p");
        assert_eq!(result, Ok(root.clone()));
        assert_eq!(mode_of(&root.join("roda")), 0o755);
        assert_eq!(mode_of(&root.join("texto")), 0o640);
        crate::util::remove_own_tree(&base);
    }

    /// O bug: cancelar uma extração de tar, gz, bz2 ou xz podia deixar a
    /// operação girando para sempre em "Cancelando…". Cada formato é
    /// cancelado de dois jeitos: antes de ler o primeiro pedaço e no meio
    /// (pausado logo no começo). Tem 10 s para terminar, sem deixar nada.
    #[test]
    fn cancelar_extracao_termina_e_nao_deixa_nada() {
        use gtk::prelude::*;
        use std::sync::{mpsc, Arc};
        use std::sync::atomic::Ordering;
        use std::time::{Duration, Instant};
        for ext in ["tar", "tar.gz", "tar.bz2", "tar.xz", "gz", "bz2", "xz", "zip"] {
            for no_meio in [false, true] {
                let quando = if no_meio { "no meio" } else { "no começo" };
                let base = temp_dir(&format!("cancelar-{ext}"));
                let archive = make_archive(&base, ext);

                let p = Arc::new(crate::jobs::Progress::default());
                let c = gtk::gio::Cancellable::new();
                if no_meio {
                    p.paused.store(true, Ordering::Relaxed);
                } else {
                    c.cancel();
                }
                let (tx, rx) = mpsc::channel();
                let (p2, c2, a2, b2) = (p.clone(), c.clone(), archive.clone(), base.clone());
                std::thread::spawn(move || {
                    let r = TaskProgress::for_test_with(&p2, &c2, |t| extract(&a2, &b2, t));
                    let _ = tx.send(r);
                });
                if no_meio {
                    // Espera a extração começar (ela para na pausa) e cancela.
                    let start = Instant::now();
                    while p.done.load(Ordering::Relaxed) == 0 {
                        assert!(start.elapsed() < Duration::from_secs(10), "{ext}: a extração não começou");
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    c.cancel();
                }

                let result = rx
                    .recv_timeout(Duration::from_secs(10))
                    .unwrap_or_else(|_| panic!("{ext}, cancelado {quando}: a extração não terminou (travou)"));
                assert!(result.is_err(), "{ext}, cancelado {quando}: devia ter sido interrompida");
                // Só sobrou o próprio arquivo comprimido (nem pasta provisória, nem resultado).
                let names: Vec<_> = fs::read_dir(&base).unwrap().map(|e| e.unwrap().file_name()).collect();
                assert_eq!(names, vec![archive.file_name().unwrap().to_owned()], "{ext}, cancelado {quando}");
                let _ = fs::remove_dir_all(&base);
            }
        }
    }

    #[test]
    fn detecta_formatos() {
        assert_eq!(Format::detect(Path::new("a.tar.gz")), Some(Format::TarGz));
        assert_eq!(Format::detect(Path::new("A.TGZ")), Some(Format::TarGz));
        assert_eq!(Format::detect(Path::new("x.zip")), Some(Format::Zip));
        assert_eq!(Format::detect(Path::new("log.gz")), Some(Format::Gz));
        assert_eq!(Format::detect(Path::new(".zip")), None);
        assert!(is_archive_name("fotos.7z"));
        assert!(!is_archive_name("nota.txt"));
        assert_eq!(stem(Path::new("fotos.tar.gz")), "fotos");
    }

    /// O bug: com um bit trocado no conteúdo, o .tar.gz era extraído sem
    /// nenhum aviso, porque a soma de verificação (no fim) não era lida.
    #[test]
    fn tar_corrompido_e_erro_e_bytes_sobrando_nao() {
        let base = temp_dir("corrompido");
        fs::write(base.join("a.bin"), noise(5000)).unwrap();
        let out = base.join("saida");
        fs::create_dir(&out).unwrap();
        for format in [Format::TarGz, Format::TarBz2, Format::TarXz] {
            let made =
                TaskProgress::for_test(|t| compress(&[base.join("a.bin")], &base, "x", format, Level::Normal, t))
                    .unwrap();
            let good = fs::read(&made).unwrap();
            let try_it = |bytes: &[u8]| {
                fs::write(&made, bytes).unwrap();
                TaskProgress::for_test(|t| extract(&made, &out, t))
            };
            let mut bad = good.clone();
            bad[2500] ^= 1;
            assert!(try_it(&bad).is_err(), "{format:?}");
            assert!(names_in(&out).is_empty(), "{format:?}: {:?}", names_in(&out));

            // Zeros no fim (fitas, pendrives) e, no gzip e no bzip2, qualquer
            // sobra: abre, como no tar do sistema.
            let mut tails = vec![vec![0u8; 512]];
            if format != Format::TarXz {
                tails.extend([b"\n".to_vec(), b"sobra no fim do arquivo".to_vec()]);
            }
            for tail in tails {
                let file = try_it(&[&good[..], &tail].concat()).unwrap();
                assert_eq!(fs::read(&file).unwrap(), noise(5000), "{format:?}");
                fs::remove_file(file).unwrap();
            }
        }
        let _ = fs::remove_dir_all(&base);
    }

    /// Item único com nome que não é UTF-8: volta com o mesmo nome, também
    /// quando ganha um número.
    #[test]
    fn extrair_item_unico_mantem_nome_que_nao_e_utf8() {
        let base = temp_dir("unico-nao-utf8");
        let file = base.join(OsStr::from_bytes(b"caf\xe9.txt"));
        if fs::write(&file, "oi").is_ok() {
            let made =
                TaskProgress::for_test(|t| compress(&[file.clone()], &base, "x", Format::Tar, Level::Normal, t)).unwrap();
            let again = TaskProgress::for_test(|t| extract(&made, &base, t)).unwrap();
            assert_eq!(again, base.join(OsStr::from_bytes(b"caf\xe9 2.txt")));
            fs::remove_file(&file).unwrap();
            assert_eq!(TaskProgress::for_test(|t| extract(&made, &base, t)).unwrap(), file);
        }
        let _ = fs::remove_dir_all(&base);
    }

    /// "tar cf x.tar a ./a" grava "./a" como atalho rígido para "a", que é
    /// o mesmo arquivo: não é um .tar danificado.
    #[test]
    fn tar_com_o_mesmo_arquivo_de_dois_jeitos() {
        let base = temp_dir("tar-repetido");
        let archive = base.join("x.tar");
        let mut b = tar::Builder::new(File::create(&archive).unwrap());
        let mut h = tar::Header::new_gnu();
        h.set_mode(0o644);
        h.set_size(2);
        b.append_data(&mut h, "a", &b"oi"[..]).unwrap();
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(tar::EntryType::Link);
        h.set_mode(0o644);
        h.set_size(0);
        h.as_gnu_mut().unwrap().name[..3].copy_from_slice(b"./a");
        h.set_link_name("a").unwrap();
        h.set_cksum();
        b.append(&h, io::empty()).unwrap();
        b.into_inner().unwrap();
        let out = TaskProgress::for_test(|t| extract(&archive, &base, t)).unwrap();
        assert_eq!(fs::read(out).unwrap(), b"oi");
        let _ = fs::remove_dir_all(&base);
    }

    /// Uma pasta privada (0700) não sai do .zip aberta para os outros; e uma
    /// só de leitura continua aceitando os arquivos dela.
    #[test]
    fn zip_mantem_pasta_privada() {
        let base = temp_dir("zip-privada");
        let src = base.join("p");
        fs::create_dir_all(src.join("ro")).unwrap();
        fs::write(src.join("ro/f"), "oi").unwrap();
        fs::set_permissions(src.join("ro"), fs::Permissions::from_mode(0o500)).unwrap();
        fs::set_permissions(&src, fs::Permissions::from_mode(0o700)).unwrap();
        let made =
            TaskProgress::for_test(|t| compress(&[src.clone()], &base, "x", Format::Zip, Level::Normal, t)).unwrap();
        let root = TaskProgress::for_test(|t| extract(&made, &base, t)).unwrap();
        assert_eq!(mode_of(&root), 0o700);
        assert_eq!(mode_of(&root.join("ro")), 0o700);
        assert_eq!(fs::read(root.join("ro/f")).unwrap(), b"oi");
        crate::util::remove_own_tree(&base);
    }

    /// O `zip` do Debian e do Ubuntu grava nomes em UTF-8 sem o indicador de
    /// UTF-8; os do DOS, em CP437, continuam lidos como CP437. Caminhos
    /// inseguros continuam de fora nos dois casos.
    #[test]
    fn zip_com_nomes_sem_o_indicador_de_utf8() {
        let base = temp_dir("zip-sem-indicador");
        let archive = base.join("x.zip");
        let mut z = zip::ZipWriter::new(File::create(&archive).unwrap());
        for name in ["p/ação 日本.txt", "p/cafÇÇ", "../fora ç"] {
            z.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            z.write_all(b"oi").unwrap();
        }
        z.finish().unwrap();
        let mut bytes = fs::read(&archive).unwrap();
        for i in 0..bytes.len() - 10 {
            // Indicadores: byte 6 do cabeçalho local e 8 do índice central.
            match bytes[i..i + 4] {
                [0x50, 0x4b, 0x03, 0x04] => bytes[i + 7] &= !0x08,
                [0x50, 0x4b, 0x01, 0x02] => bytes[i + 9] &= !0x08,
                _ => {}
            }
            // "ÇÇ" (4 bytes em UTF-8) vira "éééé" em CP437.
            if bytes[i..].starts_with("ÇÇ".as_bytes()) {
                bytes[i..i + 4].fill(0x82);
            }
        }
        fs::write(&archive, bytes).unwrap();
        let root = TaskProgress::for_test(|t| extract(&archive, &base, t)).unwrap();
        assert_eq!(names_in(&root), ["ação 日本.txt", "caféééé"]);
        assert_eq!(names_in(&base), ["p", "x.zip"]);
        let _ = fs::remove_dir_all(&base);
    }

    /// Pasta de teste com pastas aninhadas, nomes especiais e um atalho.
    fn sample_tree(base: &Path) -> PathBuf {
        let src = base.join("raiz");
        fs::create_dir_all(src.join("sub/fundo/mais")).unwrap();
        fs::create_dir_all(src.join("vazia")).unwrap();
        fs::write(src.join("ação 日本.txt"), "a").unwrap();
        fs::write(src.join("sub/linha\nnova.txt"), "b").unwrap();
        fs::write(src.join("sub/fundo/mais/c.bin"), noise(1000)).unwrap();
        fs::write(src.join("-começa com traço"), "d").unwrap();
        std::os::unix::fs::symlink("ação 日本.txt", src.join("atalho")).unwrap();
        src
    }

    fn listed_paths(items: &[Listed]) -> Vec<String> {
        let mut v: Vec<String> = items.iter().map(|i| i.path.to_string_lossy().to_string()).collect();
        v.sort();
        v
    }

    /// O conteúdo listado é o que existe, em todos os formatos, com o tipo e
    /// o tamanho certos.
    #[test]
    fn lista_o_conteudo_em_todos_os_formatos() {
        let base = temp_dir("listar");
        let src = sample_tree(&base);
        for format in WRITABLE {
            let made = TaskProgress::for_test(|t| compress(&[src.clone()], &base, "x", format, Level::Fast, t)).unwrap();
            let items = list(&made).unwrap();
            let paths = listed_paths(&items);
            for want in [
                "raiz",
                "raiz/ação 日本.txt",
                "raiz/sub/linha\nnova.txt",
                "raiz/sub/fundo/mais/c.bin",
                "raiz/vazia",
                "raiz/atalho",
                "raiz/-começa com traço",
            ] {
                assert!(paths.contains(&want.to_string()), "{format:?}: falta {want:?} em {paths:?}");
            }
            let find = |p: &str| items.iter().find(|i| i.path == Path::new(p)).unwrap();
            assert_eq!(find("raiz/sub/fundo/mais/c.bin").kind, ListedKind::File);
            assert_eq!(find("raiz/sub/fundo/mais/c.bin").size, 1000);
            assert_eq!(find("raiz/vazia").kind, ListedKind::Dir);
            assert_eq!(find("raiz/atalho").kind, ListedKind::Link);
            fs::remove_file(made).unwrap();
        }
        let _ = fs::remove_dir_all(&base);
    }

    /// Vazio, danificado, cortado, grande demais, itens demais e outro
    /// formato: cada um com a sua recusa (e nunca um travamento).
    #[test]
    fn listar_recusa_o_que_nao_presta() {
        let base = temp_dir("listar-recusa");
        // Vazios: lista vazia.
        let empty_zip = base.join("vazio.zip");
        zip::ZipWriter::new(File::create(&empty_zip).unwrap()).finish().unwrap();
        assert_eq!(list(&empty_zip), Ok(Vec::new()));
        let empty_tar = base.join("vazio.tar");
        tar::Builder::new(File::create(&empty_tar).unwrap()).into_inner().unwrap();
        assert_eq!(list(&empty_tar), Ok(Vec::new()));

        // Danificados: bit trocado (tar.gz), corte no meio (zip), lixo.
        fs::write(base.join("a.bin"), noise(5000)).unwrap();
        let gz = TaskProgress::for_test(|t| compress(&[base.join("a.bin")], &base, "g", Format::TarGz, Level::Normal, t)).unwrap();
        let mut bytes = fs::read(&gz).unwrap();
        bytes[2500] ^= 1;
        fs::write(&gz, bytes).unwrap();
        assert_eq!(list(&gz), Err(ListError::Damaged));
        let zipped = TaskProgress::for_test(|t| compress(&[base.join("a.bin")], &base, "z", Format::Zip, Level::Normal, t)).unwrap();
        let bytes = fs::read(&zipped).unwrap();
        fs::write(&zipped, &bytes[..bytes.len() / 2]).unwrap();
        assert_eq!(list(&zipped), Err(ListError::Damaged));
        for ext in ["zip", "tar.gz", "tar.bz2", "tar.xz"] {
            let junk = base.join(format!("lixo.{ext}"));
            fs::write(&junk, noise(3000)).unwrap();
            assert_eq!(list(&junk), Err(ListError::Damaged), "{ext}");
        }

        // Grande demais (sem ler nada: só o tamanho).
        let big = base.join("grande.tar.xz");
        File::create(&big).unwrap().set_len(LIST_MAX_PACKED + 1).unwrap();
        assert_eq!(list(&big), Err(ListError::TooBig));

        // Itens demais.
        let many = base.join("muitos.zip");
        let mut z = zip::ZipWriter::new(File::create(&many).unwrap());
        for i in 0..=LIST_MAX_ENTRIES {
            z.start_file(format!("{i}"), zip::write::SimpleFileOptions::default()).unwrap();
        }
        z.finish().unwrap();
        assert_eq!(list(&many), Err(ListError::TooMany));

        // Formatos de um arquivo só e outros: sem conteúdo para ver.
        assert_eq!(list(&base.join("x.gz")), Err(ListError::Unsupported));
        assert_eq!(list(&base.join("x.7z")), Err(ListError::Unsupported));
        let _ = fs::remove_dir_all(&base);
    }

    /// Descompactação que não acaba (bomba): para no teto, como "grande demais".
    #[test]
    fn listar_para_no_teto_de_dados() {
        let mut h = tar::Header::new_gnu();
        h.set_size(10 * 1024 * 1024);
        h.set_mode(0o644);
        h.set_cksum();
        let mut b = tar::Builder::new(Vec::new());
        b.append_data(&mut h, "zeros", io::repeat(0).take(10 * 1024 * 1024)).unwrap();
        let data = b.into_inner().unwrap();
        let mut tar = tar::Archive::new(Capped { inner: &data[..], left: 1024 * 1024 });
        let mut out = Listing::default();
        let r = tar.entries().map_err(|e| list_err(&e)).and_then(|e| list_tar(e, &mut out));
        assert_eq!(r, Err(ListError::TooBig));
    }

    /// Caminhos perigosos não aparecem ("..") ou aparecem como a extração
    /// os põe ("/abs" vira "abs").
    #[test]
    fn listar_mostra_o_que_a_extracao_poe() {
        let base = temp_dir("listar-perigo");
        let archive = base.join("p.tar");
        let mut b = tar::Builder::new(File::create(&archive).unwrap());
        for name in ["../fora", "/abs", "./ok/a"] {
            let mut h = tar::Header::new_gnu();
            h.set_mode(0o644);
            h.set_size(1);
            h.as_gnu_mut().unwrap().name[..name.len()].copy_from_slice(name.as_bytes());
            h.set_cksum();
            b.append(&h, &b"x"[..]).unwrap();
        }
        b.into_inner().unwrap();
        assert_eq!(listed_paths(&list(&archive).unwrap()), ["abs", "ok/a"]);

        let zipped = base.join("p.zip");
        let mut z = zip::ZipWriter::new(File::create(&zipped).unwrap());
        for name in ["../fora", "a/../b", "c/d"] {
            z.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
        }
        z.finish().unwrap();
        assert_eq!(listed_paths(&list(&zipped).unwrap()), ["b", "c/d"]);
        let _ = fs::remove_dir_all(&base);
    }

    /// Extrai só os itens pedidos, com a estrutura de dentro, em todos os
    /// formatos; o resto não aparece, e não sobra pasta provisória.
    #[test]
    fn extrai_so_os_itens_pedidos() {
        let base = temp_dir("extrair-itens");
        let src = sample_tree(&base);
        for format in WRITABLE {
            let made = TaskProgress::for_test(|t| compress(&[src.clone()], &base, "x", format, Level::Fast, t)).unwrap();
            let out = base.join("destino");
            fs::create_dir(&out).unwrap();
            let items = [
                PathBuf::from("raiz/sub/fundo"),
                PathBuf::from("raiz/ação 日本.txt"),
                // Dentro de um já pedido: vem junto, uma vez só.
                PathBuf::from("raiz/sub/fundo/mais/c.bin"),
                PathBuf::from("raiz/atalho"),
            ];
            let made_items = TaskProgress::for_test(|t| extract_items(&made, &items, &out, t)).unwrap();
            assert_eq!(made_items.len(), 3, "{format:?}");
            assert_eq!(names_in(&out), ["atalho", "ação 日本.txt", "fundo"], "{format:?}");
            assert_eq!(fs::read(out.join("fundo/mais/c.bin")).unwrap(), noise(1000));
            assert_eq!(fs::read_to_string(out.join("ação 日本.txt")).unwrap(), "a");
            assert_eq!(fs::read_link(out.join("atalho")).unwrap(), Path::new("ação 日本.txt"));

            // De novo: nada é trocado, os novos ganham número.
            let again = TaskProgress::for_test(|t| extract_items(&made, &items[..2], &out, t)).unwrap();
            let mut again = again;
            again.sort();
            assert_eq!(again, [out.join("ação 日本 2.txt"), out.join("fundo 2")], "{format:?}");
            assert!(out.join("fundo 2/mais/c.bin").exists());

            // Item que não existe no arquivo: erro, sem deixar nada.
            let r = TaskProgress::for_test(|t| extract_items(&made, &[PathBuf::from("raiz/sumiu")], &out, t));
            assert!(r.unwrap_err().contains("sumiu"), "{format:?}");
            // Caminhos que não vieram da lista: ignorados.
            let r = TaskProgress::for_test(|t| extract_items(&made, &[PathBuf::from("../raiz"), PathBuf::from("/etc")], &out, t));
            assert_eq!(r, Ok(Vec::new()));
            assert_eq!(names_in(&out).len(), 5, "{format:?}: {:?}", names_in(&out));
            fs::remove_dir_all(&out).unwrap();
            fs::remove_file(made).unwrap();
        }
        let _ = fs::remove_dir_all(&base);
    }

    /// Destino sem permissão de escrita, cancelamento e pasta de cima só de
    /// leitura dentro do arquivo.
    #[test]
    fn extrair_itens_com_erros_e_permissoes() {
        let base = temp_dir("extrair-itens-erros");
        let archive = base.join("ro.tar");
        make_tar(&archive, &[("ro/", 0o555, None), ("ro/a.txt", 0o644, Some(b"oi")), ("ro/b.txt", 0o644, Some(b"b"))]);
        let out = base.join("destino");
        fs::create_dir(&out).unwrap();
        let got = TaskProgress::for_test(|t| extract_items(&archive, &[PathBuf::from("ro/a.txt")], &out, t)).unwrap();
        assert_eq!(got, [out.join("a.txt")]);
        assert_eq!(names_in(&out), ["a.txt"]);

        // Sem permissão de escrita (como root, o sistema deixa: pula).
        let locked = base.join("trancada");
        fs::create_dir(&locked).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
        if fs::write(locked.join("teste"), "").is_err() {
            let r = TaskProgress::for_test(|t| extract_items(&archive, &[PathBuf::from("ro")], &locked, t));
            assert!(r.is_err());
            assert_eq!(fs::read_dir(&locked).unwrap().count(), 0);
        }

        // Cancelado antes de começar: erro, nada criado.
        let p = crate::jobs::Progress::default();
        let c = gtk::gio::Cancellable::new();
        gtk::prelude::CancellableExt::cancel(&c);
        let out2 = base.join("destino2");
        fs::create_dir(&out2).unwrap();
        let r = TaskProgress::for_test_with(&p, &c, |t| extract_items(&archive, &[PathBuf::from("ro")], &out2, t));
        assert!(r.is_err());
        assert_eq!(fs::read_dir(&out2).unwrap().count(), 0);
        crate::util::remove_own_tree(&base);
    }

    /// Num .zip com senha, o conteúdo aparece (os nomes não são cifrados);
    /// extrair o item sem senha funciona, e o cifrado dá erro sem sobrar nada.
    #[test]
    fn zip_com_senha_lista_e_extrai_o_que_da() {
        let base = temp_dir("zip-senha-itens");
        let archive = base.join("s.zip");
        let mut z = zip::ZipWriter::new(File::create(&archive).unwrap());
        z.start_file("livre.txt", zip::write::SimpleFileOptions::default()).unwrap();
        z.write_all(b"livre").unwrap();
        z.finish().unwrap();
        // Liga o indicador de "cifrado" de um segundo item, copiado do primeiro.
        let mut z = zip::ZipWriter::new_append(File::options().read(true).write(true).open(&archive).unwrap()).unwrap();
        z.start_file("secreto.txt", zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored)).unwrap();
        z.write_all(b"segredo").unwrap();
        z.finish().unwrap();
        let mut bytes = fs::read(&archive).unwrap();
        for i in 0..bytes.len() - 40 {
            let sig = &bytes[i..i + 4];
            let name_at = if sig == [0x50, 0x4b, 0x03, 0x04] { 30 } else if sig == [0x50, 0x4b, 0x01, 0x02] { 46 } else { continue };
            let flags_at = if name_at == 30 { 6 } else { 8 };
            if bytes[i + name_at..].starts_with(b"secreto.txt") {
                bytes[i + flags_at] |= 1;
            }
        }
        fs::write(&archive, bytes).unwrap();
        assert_eq!(listed_paths(&list(&archive).unwrap()), ["livre.txt", "secreto.txt"]);
        let out = base.join("o");
        fs::create_dir(&out).unwrap();
        let got = TaskProgress::for_test(|t| extract_items(&archive, &[PathBuf::from("livre.txt")], &out, t)).unwrap();
        assert_eq!(got, [out.join("livre.txt")]);
        let r = TaskProgress::for_test(|t| extract_items(&archive, &[PathBuf::from("secreto.txt")], &out, t));
        assert!(r.is_err(), "{r:?}");
        assert_eq!(names_in(&out), ["livre.txt"]);
        let _ = fs::remove_dir_all(&base);
    }
}
