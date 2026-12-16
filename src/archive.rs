//! Comprimir (zip) e extrair (zip, tar, tar.gz, tar.bz2, tar.xz, .gz, .bz2,
//! .xz), feitos pelo próprio Colunas, numa thread.
//!
//! - O .zip sai no formato padrão, com os nomes em UTF-8: acentos aparecem
//!   certos no Windows, no macOS e em qualquer descompactador.
//! - O arquivo é escrito primeiro com um nome provisório e só ganha o nome
//!   final quando está completo; se der erro ou for cancelado, o
//!   provisório é removido.
//! - Extrair nunca escreve fora da pasta de destino (caminhos com ".." ou
//!   absolutos são ignorados) e nunca sobrescreve nada: tudo vai primeiro
//!   para uma pasta provisória, que depois ganha um nome livre.

use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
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

/// Cria `archive` com os itens `paths` (cada um entra pelo próprio nome).
pub fn compress_zip(paths: &[PathBuf], archive: &Path, t: &TaskProgress) -> Result<(), String> {
    let total: u64 = paths.iter().map(|p| total_size(p)).sum();
    t.set_total(total);

    // Nome provisório, oculto, na mesma pasta (a troca de nome no fim é
    // instantânea). Sempre um arquivo novo: nunca abre um que já exista
    // nem segue um atalho deixado com esse nome.
    let final_name = archive.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let (temp, file) = (1..=100)
        .map(|n| {
            let name = if n == 1 { format!(".{final_name}.parcial") } else { format!(".{final_name}-{n}.parcial") };
            archive.with_file_name(name)
        })
        .find_map(|t| fs::OpenOptions::new().write(true).create_new(true).open(&t).ok().map(|f| (t, f)))
        .ok_or_else(|| io_err(archive, tr!("não foi possível criar o arquivo provisório")))?;
    let result = (|| {
        let mut zip = zip::ZipWriter::new(io::BufWriter::new(file));
        for path in paths {
            let entry = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            add_to_zip(&mut zip, path, &entry, t)?;
        }
        let mut inner = zip.finish().map_err(|e| io_err(archive, e))?;
        inner.flush().map_err(|e| io_err(archive, e))?;
        inner.get_ref().sync_all().map_err(|e| io_err(archive, e))?;
        // Nunca por cima de um arquivo que tenha aparecido nesse meio tempo.
        crate::util::rename_noreplace(&temp, archive).map_err(|e| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                io_err(archive, tr!("já existe um arquivo com este nome"))
            } else {
                io_err(archive, e)
            }
        })
    })();
    if result.is_err() {
        // Só o arquivo provisório que nós mesmos criamos.
        let _ = fs::remove_file(&temp);
    }
    result
}

fn add_to_zip<W: Write + io::Seek>(
    zip: &mut zip::ZipWriter<W>,
    path: &Path,
    entry: &str,
    t: &TaskProgress,
) -> Result<(), String> {
    if t.is_cancelled() {
        return Err("cancelado".into());
    }
    let meta = fs::symlink_metadata(path).map_err(|e| io_err(path, e))?;
    let mut options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .unix_permissions(meta.permissions().mode() & 0o7777)
        .large_file(meta.len() >= 0xFFFF_FFFF);
    if let Some(time) = zip_time(&meta) {
        options = options.last_modified_time(time);
    }

    if meta.file_type().is_symlink() {
        let target = fs::read_link(path).map_err(|e| io_err(path, e))?;
        zip.add_symlink(entry, target.to_string_lossy(), options).map_err(|e| io_err(path, e))?;
    } else if meta.is_dir() {
        zip.add_directory(format!("{entry}/"), options).map_err(|e| io_err(path, e))?;
        let mut children: Vec<PathBuf> = fs::read_dir(path)
            .map_err(|e| io_err(path, e))?
            .flatten()
            .map(|e| e.path())
            .collect();
        children.sort();
        for child in children {
            let name = child.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            add_to_zip(zip, &child, &format!("{entry}/{name}"), t)?;
        }
    } else if meta.is_file() {
        t.set_current(entry);
        zip.start_file(entry, options).map_err(|e| io_err(path, e))?;
        let mut file = File::open(path).map_err(|e| io_err(path, e))?;
        copy_with_progress(&mut file, zip, t).map_err(|e| io_err(path, e))?;
    }
    // Outros tipos (dispositivos, sockets) não vão para o zip.
    Ok(())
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
}

/// É um arquivo comprimido (que o Colunas ou o sistema sabe extrair)?
pub fn is_archive_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    Format::detect(Path::new(name)).is_some() || OTHER_EXTENSIONS.iter().any(|e| lower.ends_with(e) && lower.len() > e.len())
}

/// Nome sem a extensão de compressão: "fotos.tar.gz" → "fotos".
fn stem(path: &Path) -> String {
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let lower = name.to_lowercase();
    for (ext, _) in EXTENSIONS {
        if lower.ends_with(ext) && name.len() > ext.len() {
            return name[..name.len() - ext.len()].to_string();
        }
    }
    name
}

/// Primeiro nome livre: "fotos", "fotos 2", "fotos 3"... (o número fica
/// antes da extensão nos arquivos: "nota 2.txt").
fn free_path(dir: &Path, name: &str, is_dir: bool) -> PathBuf {
    let first = dir.join(name);
    if fs::symlink_metadata(&first).is_err() {
        return first;
    }
    let (base, ext) = match name.rfind('.') {
        Some(i) if !is_dir && i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    (2..)
        .map(|n| dir.join(format!("{base} {n}{ext}")))
        .find(|p| fs::symlink_metadata(p).is_err())
        .expect("sempre há um nome livre")
}

/// Leitor que soma o andamento conforme o arquivo comprimido é lido.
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

    let result = extract_into(archive, format, &temp, t).and_then(|()| place(archive, &temp, dest_dir));
    if result.is_err() {
        // Só a pasta provisória que nós mesmos criamos (extração incompleta),
        // mesmo que já tenha pastas só de leitura dentro.
        crate::util::remove_own_tree(&temp);
    }
    result
}

fn extract_into(archive: &Path, format: Format, temp: &Path, t: &TaskProgress) -> Result<(), String> {
    let file = File::open(archive).map_err(|e| io_err(archive, e))?;
    let size = file.metadata().map(|m| m.len()).unwrap_or(0);
    let reader = BufReader::new(file);
    let counted = Counting { inner: reader, t };
    match format {
        Format::Zip => extract_zip(archive, temp, t),
        Format::Tar => {
            t.set_total(size);
            extract_tar(counted, archive, temp, t)
        }
        Format::TarGz => {
            t.set_total(size);
            extract_tar(flate2::read::MultiGzDecoder::new(counted), archive, temp, t)
        }
        Format::TarBz2 => {
            t.set_total(size);
            extract_tar(bzip2::read::MultiBzDecoder::new(counted), archive, temp, t)
        }
        Format::TarXz => {
            t.set_total(size);
            extract_tar(xz2::read::XzDecoder::new_multi_decoder(counted), archive, temp, t)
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

fn extract_tar(reader: impl Read, archive: &Path, temp: &Path, t: &TaskProgress) -> Result<(), String> {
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
        if entry.header().entry_type() == tar::EntryType::Directory {
            folders.push(entry);
            continue;
        }
        // Arquivo repetido no .tar: o tar do sistema grava a repetição como
        // "atalho rígido para si mesmo", que não tem o que extrair.
        if entry.header().entry_type() == tar::EntryType::Link {
            let own = entry.path().map(|p| p.into_owned()).ok();
            let target = entry.link_name().ok().flatten().map(|p| p.into_owned());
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
    Ok(())
}

fn extract_zip(archive: &Path, temp: &Path, t: &TaskProgress) -> Result<(), String> {
    let file = File::open(archive).map_err(|e| io_err(archive, e))?;
    let mut zip = zip::ZipArchive::new(BufReader::new(file)).map_err(|e| io_err(archive, e))?;
    let total: u64 = (0..zip.len()).filter_map(|i| zip.by_index_raw(i).ok().map(|f| f.size())).sum();
    t.set_total(total);

    // Atalhos ficam para o fim: assim nenhum arquivo é escrito "através"
    // de um atalho que aponte para fora da pasta.
    let mut links: Vec<(PathBuf, String)> = Vec::new();
    for i in 0..zip.len() {
        if t.is_cancelled() {
            return Err("cancelado".into());
        }
        let mut entry = zip.by_index(i).map_err(|e| io_err(archive, e))?;
        let Some(rel) = entry.enclosed_name() else { continue }; // caminho inseguro: ignora
        let out = temp.join(&rel);
        if entry.is_dir() {
            fs::create_dir_all(&out).map_err(|e| io_err(&out, e))?;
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
            let name = only.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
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
            let moved = move_to_free_name(only, dest_dir, &name, is_dir);
            if let Some(mode) = locked {
                let now = moved.as_ref().map(PathBuf::as_path).unwrap_or(only.as_path());
                let _ = fs::set_permissions(now, fs::Permissions::from_mode(mode));
            }
            let target = moved?;
            fs::remove_dir(temp).map_err(|e| io_err(temp, e))?;
            Ok(target)
        }
        _ => move_to_free_name(temp, dest_dir, &stem(archive), true),
    }
}

/// Dá a `from` o primeiro nome livre em `dir` ("fotos", "fotos 2"...).
/// Nunca troca um item existente: se o nome for ocupado no último
/// instante, tenta o próximo.
fn move_to_free_name(from: &Path, dir: &Path, name: &str, is_dir: bool) -> Result<PathBuf, String> {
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
        TaskProgress::for_test(|t| compress_zip(&[src.clone()], &archive, t)).unwrap();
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
        TaskProgress::for_test(|t| compress_zip(&[base.join("nota.txt")], &archive, t)).unwrap();
        assert_eq!(fs::read_to_string(base.join("vitima.txt")).unwrap(), "não pode mudar");
        let z = zip::ZipArchive::new(File::open(&archive).unwrap()).unwrap();
        assert_eq!(z.file_names().collect::<Vec<_>>(), vec!["nota.txt"]);
        let _ = fs::remove_dir_all(&base);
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
}
