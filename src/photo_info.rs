//! Metadados de fotos para o painel de pré-visualização: dimensões e os
//! dados EXIF gravados pela câmera ou pelo celular (modelo, lente, data,
//! exposição, abertura, ISO, distância focal, flash e localização).
//!
//! Função síncrona: chame numa thread (ex.: gio::spawn_blocking).

use std::path::Path;

use exif::{In, Tag, Value};
use gtk::gdk_pixbuf::Pixbuf;

/// Linhas (título, valor) prontas para mostrar.
pub fn read(path: &Path) -> Vec<(String, String)> {
    let mut rows = Vec::new();

    if let Some((_, w, h)) = Pixbuf::file_info(path) {
        let megapixels = (w as f64 * h as f64) / 1_000_000.0;
        let mp = if megapixels >= 1.0 {
            format!(" ({} MP)", decimal(megapixels, 1))
        } else {
            String::new()
        };
        rows.push((tr!("Dimensões").to_string(), format!("{}{mp}", tr!("{} × {} pixels", w, h))));
    }

    let Ok(file) = std::fs::File::open(path) else { return rows };
    let mut reader = std::io::BufReader::new(file);
    let Ok(exif) = exif::Reader::new().read_from_container(&mut reader) else {
        return rows;
    };

    let text = |tag: Tag| -> Option<String> {
        let field = exif.get_field(tag, In::PRIMARY)?;
        match &field.value {
            Value::Ascii(parts) => {
                let s = parts
                    .iter()
                    .map(|p| String::from_utf8_lossy(p).trim().trim_end_matches('\0').to_string())
                    .collect::<Vec<_>>()
                    .join(" ");
                (!s.trim().is_empty()).then(|| s.trim().to_string())
            }
            _ => None,
        }
    };
    let rational = |tag: Tag| -> Option<f64> {
        let field = exif.get_field(tag, In::PRIMARY)?;
        match &field.value {
            Value::Rational(v) => v.first().filter(|r| r.denom != 0).map(|r| r.to_f64()),
            Value::SRational(v) => v.first().filter(|r| r.denom != 0).map(|r| r.to_f64()),
            _ => None,
        }
    };
    let uint = |tag: Tag| -> Option<u32> { exif.get_field(tag, In::PRIMARY)?.value.get_uint(0) };

    // Data em que a foto foi tirada: "2024:05:01 14:30:00" → "01/05/2024 às 14:30"
    if let Some(dt) = text(Tag::DateTimeOriginal).or_else(|| text(Tag::DateTime)) {
        rows.push((tr!("Tirada em").to_string(), format_exif_date(&dt)));
    }

    // Câmera: evita "Canon Canon EOS R6".
    let make = text(Tag::Make).unwrap_or_default();
    let model = text(Tag::Model).unwrap_or_default();
    let camera = if model.to_lowercase().starts_with(&make.to_lowercase()) || make.is_empty() {
        model
    } else {
        format!("{make} {model}")
    };
    if !camera.trim().is_empty() {
        rows.push((tr!("Câmera").to_string(), camera));
    }
    if let Some(lens) = text(Tag::LensModel) {
        rows.push((tr!("Lente").to_string(), lens));
    }

    if let Some(focal) = rational(Tag::FocalLength) {
        let mut v = format!("{} mm", decimal(focal, 1));
        if let Some(eq) = uint(Tag::FocalLengthIn35mmFilm).filter(|e| *e > 0) {
            v.push_str(&tr!(" (equivale a {} mm)", eq));
        }
        rows.push((tr!("Distância focal").to_string(), v));
    }
    if let Some(f) = rational(Tag::FNumber) {
        rows.push((tr!("Abertura").to_string(), format!("f/{}", decimal(f, 1))));
    }
    if let Some(t) = rational(Tag::ExposureTime) {
        let v = if t > 0.0 && t < 1.0 {
            tr!("{} s", format!("1/{}", (1.0 / t).round() as u64))
        } else {
            tr!("{} s", decimal(t, 1))
        };
        rows.push((tr!("Exposição").to_string(), v));
    }
    if let Some(iso) = uint(Tag::PhotographicSensitivity) {
        rows.push(("ISO".to_string(), iso.to_string()));
    }
    if let Some(flash) = uint(Tag::Flash) {
        let v = if flash & 1 == 1 { tr!("Disparado") } else { tr!("Não disparado") };
        rows.push((tr!("Flash").to_string(), v.to_string()));
    }

    // Localização (GPS), em graus decimais.
    let coord = |value_tag: Tag, ref_tag: Tag| -> Option<f64> {
        let field = exif.get_field(value_tag, In::PRIMARY)?;
        let Value::Rational(v) = &field.value else { return None };
        if v.len() < 3 || v.iter().any(|r| r.denom == 0) {
            return None;
        }
        let deg = v[0].to_f64() + v[1].to_f64() / 60.0 + v[2].to_f64() / 3600.0;
        let negative = text(ref_tag).map(|r| r == "S" || r == "W").unwrap_or(false);
        Some(if negative { -deg } else { deg })
    };
    if let (Some(lat), Some(lon)) = (
        coord(Tag::GPSLatitude, Tag::GPSLatitudeRef),
        coord(Tag::GPSLongitude, Tag::GPSLongitudeRef),
    ) {
        rows.push((tr!("Local").to_string(), format!("{}; {}", decimal(lat, 5), decimal(lon, 5))));
    }

    rows
}

/// Data e hora em que a foto foi tirada ("2024-05-01", "14h30") e a câmera,
/// para o renomear em lote. Função síncrona: chame numa thread.
pub fn date_and_camera(path: &Path) -> (Option<(String, String)>, Option<String>) {
    let Ok(file) = std::fs::File::open(path) else { return (None, None) };
    let mut reader = std::io::BufReader::new(file);
    let Ok(exif) = exif::Reader::new().read_from_container(&mut reader) else {
        return (None, None);
    };
    let text = |tag: Tag| -> Option<String> {
        let field = exif.get_field(tag, In::PRIMARY)?;
        match &field.value {
            Value::Ascii(parts) => {
                let s = parts
                    .iter()
                    .map(|p| String::from_utf8_lossy(p).trim().trim_end_matches('\0').to_string())
                    .collect::<Vec<_>>()
                    .join(" ");
                (!s.trim().is_empty()).then(|| s.trim().to_string())
            }
            _ => None,
        }
    };
    let date = text(Tag::DateTimeOriginal).or_else(|| text(Tag::DateTime)).and_then(|raw| {
        // "AAAA:MM:DD HH:MM:SS"
        let p: Vec<&str> = raw.split(|c| c == ':' || c == ' ').collect();
        (p.len() >= 5 && p[0].len() == 4 && p[0] != "0000")
            .then(|| (format!("{}-{}-{}", p[0], p[1], p[2]), format!("{}h{}", p[3], p[4])))
    });
    let make = text(Tag::Make).unwrap_or_default();
    let model = text(Tag::Model).unwrap_or_default();
    let camera = if model.to_lowercase().starts_with(&make.to_lowercase()) || make.is_empty() {
        model
    } else {
        format!("{make} {model}")
    };
    (date, (!camera.trim().is_empty()).then_some(camera))
}

/// Número com o separador decimal do idioma, sem zeros inúteis.
fn decimal(value: f64, places: usize) -> String {
    let s = format!("{value:.places$}");
    let s = if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        s
    };
    s.replace('.', &crate::i18n::decimal_separator().to_string())
}

fn format_exif_date(raw: &str) -> String {
    // "AAAA:MM:DD HH:MM:SS"
    let parts: Vec<&str> = raw.split(|c| c == ':' || c == ' ').collect();
    let n: Vec<i32> = parts.iter().take(5).filter_map(|p| p.parse().ok()).collect();
    if let [y, mo, d, h, mi] = n[..] {
        tr!("{} às {}", crate::i18n::format_day(y, mo, d), crate::i18n::format_hm(h, mi))
    } else {
        raw.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeros_e_datas() {
        assert_eq!(decimal(2.80, 1), "2,8");
        assert_eq!(decimal(35.0, 1), "35");
        assert_eq!(format_exif_date("2024:05:01 14:30:00"), "01/05/2024 às 14:30");
    }
}
