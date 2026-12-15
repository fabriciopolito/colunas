//! Miniaturas: primeiro procura no cache do freedesktop (~/.cache/thumbnails),
//! o mesmo que o Nemo usa. Se não houver e o arquivo for uma imagem, gera a
//! miniatura com gdk-pixbuf numa thread separada e grava no cache.

use std::path::PathBuf;

use gtk::gdk_pixbuf::{Colorspace, Pixbuf};
use gtk::prelude::*;
use gtk::{gio, glib};

/// Imagem crua que pode atravessar threads com segurança.
struct RawImage {
    bytes: glib::Bytes,
    has_alpha: bool,
    width: i32,
    height: i32,
    rowstride: i32,
}

impl RawImage {
    fn from_pixbuf(pb: &Pixbuf) -> Option<Self> {
        if pb.colorspace() != Colorspace::Rgb || pb.bits_per_sample() != 8 {
            return None;
        }
        Some(Self {
            bytes: pb.read_pixel_bytes(),
            has_alpha: pb.has_alpha(),
            width: pb.width(),
            height: pb.height(),
            rowstride: pb.rowstride(),
        })
    }

    fn into_pixbuf(self) -> Pixbuf {
        Pixbuf::from_bytes(
            &self.bytes,
            Colorspace::Rgb,
            self.has_alpha,
            8,
            self.width,
            self.height,
            self.rowstride,
        )
    }
}

const APPIMAGE_TYPE: &str = "application/vnd.appimage";

/// Tipos que ganham miniatura nas listagens (ícones, lista, colunas,
/// galeria). AppImage: o ícone do app, do cache do freedesktop ou gerado
/// pelo gerador de miniaturas do sistema (ver generate_appimage). Sem
/// nenhum dos dois, fica o ícone de sempre.
pub fn wants_thumbnail(content_type: &str) -> bool {
    content_type.starts_with("image/")
        || content_type.starts_with("video/")
        || content_type == "application/pdf"
        || content_type == APPIMAGE_TYPE
}

fn thumbnail_dir(size_name: &str) -> PathBuf {
    glib::user_cache_dir().join("thumbnails").join(size_name)
}

fn thumbnail_file_name(uri: &str) -> String {
    let md5 = glib::compute_checksum_for_data(glib::ChecksumType::Md5, uri.as_bytes())
        .map(|s| s.to_string())
        .unwrap_or_default();
    format!("{md5}.png")
}

/// Redimensiona mantendo a proporção para caber em `max` x `max` (sem ampliar).
fn fit(pb: &Pixbuf, max: i32) -> Pixbuf {
    let (w, h) = (pb.width(), pb.height());
    if w <= max && h <= max {
        return pb.clone();
    }
    let scale = (max as f64 / w as f64).min(max as f64 / h as f64);
    let nw = ((w as f64 * scale).round() as i32).max(1);
    let nh = ((h as f64 * scale).round() as i32).max(1);
    pb.scale_simple(nw, nh, gtk::gdk_pixbuf::InterpType::Bilinear)
        .unwrap_or_else(|| pb.clone())
}

/// Procura uma miniatura válida no cache (roda dentro da thread).
/// `reject_blank` (só GIF): miniatura toda transparente não vale, pois é a
/// do 1º quadro vazio, gravada antes; ela é gerada de novo.
fn from_cache(uri: &str, mtime: i64, extra: Option<PathBuf>, max: i32, reject_blank: bool) -> Option<Pixbuf> {
    let name = thumbnail_file_name(uri);
    // Para miniaturas pequenas, o tamanho "normal" (128 px) é mais leve.
    let order: &[&str] = if max <= 128 {
        &["normal", "large", "x-large", "xx-large"]
    } else {
        &["large", "x-large", "xx-large", "normal"]
    };
    let mut candidates: Vec<PathBuf> = order
        .iter()
        .map(|d| thumbnail_dir(d).join(&name))
        .collect();
    if let Some(p) = extra {
        candidates.insert(0, p);
    }

    for path in candidates {
        if !path.exists() {
            continue;
        }
        let Ok(pb) = Pixbuf::from_file(&path) else {
            continue;
        };
        // Confere se a miniatura é da versão atual do arquivo.
        if let Some(thumb_mtime) = pb.option("tEXt::Thumb::MTime") {
            if mtime != 0 && thumb_mtime.parse::<i64>().ok() != Some(mtime) {
                continue;
            }
        }
        if reject_blank && !crate::gif_preview::has_visible_pixel(&pb) {
            continue;
        }
        return Some(fit(&pb, max));
    }
    None
}

/// Gera a miniatura de uma imagem local e grava no cache (roda na thread).
/// `is_gif`: GIF animado usa o primeiro quadro com conteúdo (gif_preview);
/// os outros formatos seguem como sempre.
fn generate(path: &std::path::Path, uri: &str, mtime: i64, max: i32, is_gif: bool) -> Option<Pixbuf> {
    // Evita arquivos enormes (ex.: fotos panorâmicas de centenas de MB).
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() > 150 * 1024 * 1024 {
        return None;
    }
    let (_fmt, w, h) = Pixbuf::file_info(path)?;
    let poster = if is_gif { crate::gif_preview::animated_poster(path) } else { None };
    let pb = if let Some(poster) = poster {
        fit(&poster, 256)
    } else if w > 256 || h > 256 {
        Pixbuf::from_file_at_scale(path, 256, 256, true).ok()?
    } else {
        Pixbuf::from_file(path).ok()?
    };
    let pb = pb.apply_embedded_orientation().unwrap_or(pb);

    // Só grava no cache se a imagem original for maior que a miniatura
    // (GIF todo transparente não é gravado: ficaria vazio no cache).
    let blank_gif = is_gif && !crate::gif_preview::has_visible_pixel(&pb);
    if (w > 256 || h > 256) && !blank_gif {
        save_to_cache(&pb, uri, mtime);
    }
    Some(fit(&pb, max))
}

/// Limite de tempo do gerador do sistema. Medido: ~0,13 s por AppImage,
/// qualquer tamanho (só o ícone é lido). O limite cobre disco lento e
/// barra arquivo malformado que deixe o gerador preso.
const APPIMAGE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Um gerador por vez no Colunas inteiro (várias visualizações podem
/// pedir o mesmo arquivo ao mesmo tempo).
static GENERATING: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn generate_appimage(path: &std::path::Path, uri: &str, mtime: i64, max: i32) -> Option<Pixbuf> {
    // Sem data não dá para validar o cache; servidor montado (gvfs) fica de fora.
    if mtime == 0 || path.starts_with(glib::user_runtime_dir().join("gvfs")) {
        return None;
    }
    let thumbnailer = crate::system_thumbnailer::find_for(APPIMAGE_TYPE)?;
    let _one_at_a_time = GENERATING.lock().unwrap_or_else(|e| e.into_inner());
    // Outra visualização pode ter gerado enquanto esta esperava a vez.
    if let Some(pb) = from_cache(uri, mtime, None, max, false) {
        return Some(pb);
    }
    if failed_before(uri, mtime) {
        return None;
    }
    let dir = private_dir(&thumbnail_dir("large"))?;
    let out = dir.join(format!("{}.colunas-{}-gerando.png", thumbnail_file_name(uri), std::process::id()));
    let _ = std::fs::remove_file(&out);
    let ok = thumbnailer.run(path, uri, &out, 256, APPIMAGE_TIMEOUT);
    let pb = if ok { load_generated(&out) } else { None };
    let _ = std::fs::remove_file(&out);
    match pb {
        Some(pb) => {
            save_to_cache(&pb, uri, mtime);
            Some(fit(&pb, max))
        }
        None => {
            record_failure(uri, mtime);
            None
        }
    }
}

/// Lê o PNG do gerador com tamanho conferido antes (um gerador com
/// defeito não faz o Colunas abrir uma imagem gigante).
fn load_generated(out: &std::path::Path) -> Option<Pixbuf> {
    let (_, w, h) = Pixbuf::file_info(out)?;
    if !(1..=1024).contains(&w) || !(1..=1024).contains(&h) {
        return None;
    }
    let pb = Pixbuf::from_file(out).ok()?;
    Some(fit(&pb, 256))
}

/// Pasta só do usuário (0700), criada se faltar.
fn private_dir(dir: &std::path::Path) -> Option<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).ok()?;
    Some(dir.to_path_buf())
}

fn fail_dir() -> PathBuf {
    thumbnail_dir("fail").join("colunas")
}

fn failed_before(uri: &str, mtime: i64) -> bool {
    failed_in(&fail_dir(), uri, mtime)
}

fn failed_in(dir: &std::path::Path, uri: &str, mtime: i64) -> bool {
    let path = dir.join(thumbnail_file_name(uri));
    if !path.exists() {
        return false;
    }
    Pixbuf::from_file(&path)
        .ok()
        .and_then(|pb| pb.option("tEXt::Thumb::MTime"))
        .and_then(|m| m.parse::<i64>().ok())
        == Some(mtime)
}

fn record_failure(uri: &str, mtime: i64) {
    record_failure_in(&fail_dir(), uri, mtime);
}

fn record_failure_in(dir: &std::path::Path, uri: &str, mtime: i64) {
    use std::os::unix::fs::PermissionsExt;
    let Some(dir) = private_dir(dir) else { return };
    let Some(pb) = Pixbuf::new(Colorspace::Rgb, true, 8, 1, 1) else { return };
    pb.fill(0);
    let final_path = dir.join(thumbnail_file_name(uri));
    let tmp_path = dir.join(format!("{}.colunas-{}.tmp", thumbnail_file_name(uri), std::process::id()));
    let mtime = mtime.to_string();
    let options = [("tEXt::Thumb::URI", uri), ("tEXt::Thumb::MTime", mtime.as_str()), ("tEXt::Software", "Colunas")];
    if pb.savev(&tmp_path, "png", &options).is_ok() {
        let _ = std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o600));
        if std::fs::rename(&tmp_path, &final_path).is_ok() {
            return;
        }
    }
    let _ = std::fs::remove_file(&tmp_path);
}

fn save_to_cache(pb: &Pixbuf, uri: &str, mtime: i64) {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

    let dir = thumbnail_dir("large");
    if std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .is_err()
    {
        return;
    }
    let final_path = dir.join(thumbnail_file_name(uri));
    let tmp_path = dir.join(format!(
        "{}.colunas-{}.tmp",
        thumbnail_file_name(uri),
        std::process::id()
    ));
    let mtime_str = mtime.to_string();
    let options = [
        ("tEXt::Thumb::URI", uri),
        ("tEXt::Thumb::MTime", mtime_str.as_str()),
        ("tEXt::Software", "Colunas"),
    ];
    if pb.savev(&tmp_path, "png", &options).is_ok() {
        let _ = std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o600));
        if std::fs::rename(&tmp_path, &final_path).is_err() {
            let _ = std::fs::remove_file(&tmp_path);
        }
    } else {
        let _ = std::fs::remove_file(&tmp_path);
    }
}

/// Retorna uma miniatura de até `max` pixels para o arquivo, sem travar a
/// interface. `None` se não houver como gerar (o chamador mostra o ícone).
pub async fn preview_pixbuf(file: gio::File, info: gio::FileInfo, max: i32) -> Option<Pixbuf> {
    let uri = file.uri().to_string();
    let mtime = info
        .modification_date_time()
        .map(|d| d.to_unix())
        .unwrap_or(0);
    let content_type = crate::util::content_type(&info).unwrap_or_default();
    let extra = info
        .has_attribute("thumbnail::path")
        .then(|| info.attribute_byte_string("thumbnail::path"))
        .flatten()
        .map(|s| PathBuf::from(s.as_str()));
    let local_path = file.path();

    // SVG nunca é aberto aqui dentro: vem do cache ou é desenhado no
    // processo filho seguro (svg_preview).
    if crate::svg_preview::is_svg_type(&content_type) {
        return svg_thumbnail(file, uri, mtime, extra, max).await;
    }

    let raw = gio::spawn_blocking(move || {
        let is_gif = crate::gif_preview::is_gif(&content_type);
        let pb = from_cache(&uri, mtime, extra, max, is_gif).or_else(|| {
            let path = local_path?;
            if content_type.starts_with("image/") {
                generate(&path, &uri, mtime, max, is_gif)
            } else if content_type == APPIMAGE_TYPE {
                generate_appimage(&path, &uri, mtime, max)
            } else {
                None
            }
        })?;
        RawImage::from_pixbuf(&pb)
    })
    .await
    .ok()
    .flatten()?;

    Some(raw.into_pixbuf())
}

/// Miniatura de SVG: do cache (válida só se o MTime bate com o arquivo) ou
/// desenhada com segurança e gravada no cache "large" (256 px), para a
/// próxima vez sair na hora. Arquivo mudou = MTime novo = desenha de novo.
async fn svg_thumbnail(
    file: gio::File,
    uri: String,
    mtime: i64,
    extra: Option<PathBuf>,
    max: i32,
) -> Option<Pixbuf> {
    let cache_uri = uri.clone();
    let cached = gio::spawn_blocking(move || {
        from_cache(&cache_uri, mtime, extra, max, false).and_then(|pb| RawImage::from_pixbuf(&pb))
    })
    .await
    .ok()
    .flatten();
    if let Some(raw) = cached {
        return Some(raw.into_pixbuf());
    }
    // Como nas outras imagens: só gera de arquivos locais.
    file.path()?;
    let rendered = crate::svg_preview::render_file(&file, 256, 256, None).await.ok()?;
    let raw = RawImage::from_pixbuf(&rendered.pixbuf)?;
    let fitted = gio::spawn_blocking(move || {
        let pb = raw.into_pixbuf();
        if mtime != 0 {
            save_to_cache(&pb, &uri, mtime);
        }
        RawImage::from_pixbuf(&fit(&pb, max))
    })
    .await
    .ok()
    .flatten()?;
    Some(fitted.into_pixbuf())
}

/// Imagem grande (até `max` pixels no lado maior), lida numa thread e já
/// virada conforme a orientação gravada pela câmera. `is_gif`: GIF animado
/// usa o primeiro quadro com conteúdo (gif_preview).
pub async fn load_large(path: PathBuf, max: i32, is_gif: bool) -> Option<Pixbuf> {
    let raw = gio::spawn_blocking(move || {
        let (_, w, h) = Pixbuf::file_info(&path)?;
        let poster = if is_gif { crate::gif_preview::animated_poster_at(&path, max) } else { None };
        let pb = if let Some(poster) = poster {
            poster
        } else if w > max || h > max {
            Pixbuf::from_file_at_scale(&path, max, max, true).ok()?
        } else {
            Pixbuf::from_file(&path).ok()?
        };
        let pb = pb.apply_embedded_orientation().unwrap_or(pb);
        RawImage::from_pixbuf(&pb)
    })
    .await
    .ok()
    .flatten()?;
    Some(raw.into_pixbuf())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Quem ganha miniatura nas listagens: os mesmos de antes (fotos,
    /// vídeos, PDF) e o AppImage. O resto continua só com o ícone.
    #[test]
    fn tipos_com_miniatura() {
        for ct in ["image/png", "image/jpeg", "image/svg+xml", "image/gif", "video/mp4", "application/pdf", "application/vnd.appimage"] {
            assert!(wants_thumbnail(ct), "{ct}");
        }
        for ct in [
            "",
            "text/plain",
            "application/x-executable",
            "application/x-iso9660-appimage",
            "application/x-shellscript",
            "application/zip",
            "application/octet-stream",
            "audio/mpeg",
            "inode/directory",
        ] {
            assert!(!wants_thumbnail(ct), "{ct}");
        }
    }

    /// Falha registrada vale só para a mesma versão do arquivo: AppImage
    /// atualizado (data nova) é tentado de novo.
    #[test]
    fn registro_de_falha_por_versao() {
        let dir = std::env::temp_dir().join(format!("colunas-teste-fail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let uri = "file:///home/u/app%20novo.AppImage";
        assert!(!failed_in(&dir, uri, 1000));
        record_failure_in(&dir, uri, 1000);
        assert!(failed_in(&dir, uri, 1000));
        assert!(!failed_in(&dir, uri, 2000));
        assert!(!failed_in(&dir, "file:///outro.AppImage", 1000));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// PNG do gerador: tamanho conferido antes de abrir.
    #[test]
    fn confere_png_gerado() {
        let dir = std::env::temp_dir().join(format!("colunas-teste-gerado-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let save = |name: &str, w: i32, h: i32| {
            let p = dir.join(name);
            Pixbuf::new(Colorspace::Rgb, true, 8, w, h).unwrap().savev(&p, "png", &[]).unwrap();
            p
        };
        let ok = load_generated(&save("ok.png", 512, 512)).unwrap();
        assert_eq!((ok.width(), ok.height()), (256, 256));
        assert!(load_generated(&save("grande.png", 4000, 10)).is_none());
        std::fs::write(dir.join("lixo.png"), b"nao e png").unwrap();
        assert!(load_generated(&dir.join("lixo.png")).is_none());
        assert!(load_generated(&dir.join("nao-existe.png")).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A miniatura do AppImage vem do cache do freedesktop pelo mesmo
    /// caminho das outras: URI + data de modificação. Data diferente
    /// (AppImage atualizado) = cache ignorado, volta o ícone normal.
    #[test]
    fn appimage_usa_miniatura_do_cache() {
        let uri = format!("file:///tmp/colunas-teste-appimage-{}/app.appimage", std::process::id());
        let pb = Pixbuf::new(Colorspace::Rgb, true, 8, 256, 256).unwrap();
        pb.fill(0x3366ffff);
        let dir = std::env::temp_dir().join(format!("colunas-teste-cache-appimage-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let thumb = dir.join("t.png");
        pb.savev(&thumb, "png", &[("tEXt::Thumb::URI", uri.as_str()), ("tEXt::Thumb::MTime", "1000")]).unwrap();

        let got = from_cache(&uri, 1000, Some(thumb.clone()), 64, false).unwrap();
        assert_eq!((got.width(), got.height()), (64, 64));
        assert!(from_cache(&uri, 2000, Some(thumb), 64, false).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
