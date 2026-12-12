//! GIF: o Colunas não anima. Mostra um quadro que tenha conteúdo e, no
//! painel, avisa quando o GIF é animado (com um botão para abrir no
//! visualizador de imagens padrão). Só arquivos `image/gif` passam por aqui.
//!
//! GIFs otimizados costumam ter o 1º quadro vazio (transparente) e o
//! desenho chega nos quadros seguintes: lido do jeito comum, esse GIF
//! aparecia em branco. A capa é o primeiro quadro com algum pixel visível.
//!
//! Tudo aqui roda dentro de uma thread: a animação do gdk-pixbuf não sai
//! dela; quem chama recebe só a imagem pronta.

use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

use gtk::gdk_pixbuf::{Pixbuf, PixbufAnimation};
use gtk::prelude::*;

/// O mesmo limite das miniaturas (arquivos enormes ficam de fora).
const MAX_FILE_BYTES: u64 = 150 * 1024 * 1024;
/// Quantos quadros, no máximo, procurar até achar um com conteúdo.
const MAX_SCAN_FRAMES: usize = 50;
/// Tempo máximo procurando (GIFs enormes com muitos quadros vazios).
const SCAN_BUDGET: Duration = Duration::from_millis(1500);

pub fn is_gif(content_type: &str) -> bool {
    content_type == "image/gif"
}

/// Abre o GIF como animação, se o tamanho do arquivo permitir.
fn open(path: &Path) -> Option<PixbufAnimation> {
    let size = std::fs::metadata(path).ok()?.len();
    if size > MAX_FILE_BYTES {
        return None;
    }
    PixbufAnimation::from_file(path).ok()
}

/// O GIF tem mais de um quadro?
pub fn is_animated(path: &Path) -> bool {
    open(path).map(|a| !a.is_static_image()).unwrap_or(false)
}

/// Capa de um GIF animado: o primeiro quadro com algum pixel visível.
/// `None` se o GIF não for animado, se não der para ler ou se nenhum
/// quadro tiver conteúdo: aí quem chama segue o caminho de sempre, e o
/// resultado é exatamente o de antes.
pub fn animated_poster(path: &Path) -> Option<Pixbuf> {
    let anim = open(path)?;
    if anim.is_static_image() {
        return None;
    }
    let started = Instant::now();
    // Relógio próprio, só para andar os quadros (não depende da hora real).
    let mut clock = SystemTime::UNIX_EPOCH + Duration::from_secs(1);
    let iter = anim.iter(Some(clock));
    for _ in 0..MAX_SCAN_FRAMES {
        let frame = iter.pixbuf();
        if has_visible_pixel(&frame) {
            // O quadro do iterador é reaproveitado ao avançar: guarda uma cópia.
            return frame.copy();
        }
        // Sem próximo quadro (a animação acabou) ou tempo esgotado: desiste.
        let delay = iter.delay_time()?;
        if started.elapsed() > SCAN_BUDGET {
            return None;
        }
        clock += delay.max(Duration::from_millis(10));
        iter.advance(clock);
    }
    None
}

/// A capa (ver `animated_poster`) reduzida para caber em `max` × `max`,
/// sem ampliar (Galeria e Quick Look).
pub fn animated_poster_at(path: &Path, max: i32) -> Option<Pixbuf> {
    let pb = animated_poster(path)?;
    let (w, h) = (pb.width(), pb.height());
    if w <= max && h <= max {
        return Some(pb);
    }
    let scale = (max as f64 / w as f64).min(max as f64 / h as f64);
    let nw = ((w as f64 * scale).round() as i32).max(1);
    let nh = ((h as f64 * scale).round() as i32).max(1);
    Some(pb.scale_simple(nw, nh, gtk::gdk_pixbuf::InterpType::Bilinear).unwrap_or(pb))
}

/// Algum pixel não é totalmente transparente? (Sem canal alfa: sim.)
pub fn has_visible_pixel(pb: &Pixbuf) -> bool {
    if !pb.has_alpha() || pb.n_channels() != 4 || pb.bits_per_sample() != 8 {
        return true;
    }
    let bytes = pb.read_pixel_bytes();
    let data: &[u8] = &bytes;
    let (w, h, stride) = (pb.width().max(0) as usize, pb.height().max(0) as usize, pb.rowstride().max(0) as usize);
    for y in 0..h {
        let start = y * stride;
        let Some(row) = data.get(start..start + w * 4) else { break };
        if row.chunks_exact(4).any(|px| px[3] != 0) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn sample(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/gif_samples").join(name)
    }

    /// Cor (r, g, b, a) do pixel do meio.
    fn center(pb: &Pixbuf) -> [u8; 4] {
        let bytes = pb.read_pixel_bytes();
        let n = pb.n_channels() as usize;
        let i = (pb.height() / 2) as usize * pb.rowstride() as usize + (pb.width() / 2) as usize * n;
        let alpha = if pb.has_alpha() { bytes[i + 3] } else { 255 };
        [bytes[i], bytes[i + 1], bytes[i + 2], alpha]
    }

    #[test]
    fn so_o_tipo_gif() {
        assert!(is_gif("image/gif"));
        for other in ["image/png", "image/jpeg", "image/webp", "image/svg+xml", "video/mp4", ""] {
            assert!(!is_gif(other), "{other}");
        }
    }

    #[test]
    fn detecta_animado() {
        assert!(is_animated(&sample("animado.gif")));
        assert!(is_animated(&sample("animado-1o-quadro-vazio.gif")));
        assert!(!is_animated(&sample("estatico.gif")));
        assert!(!is_animated(&sample("nao-existe.gif")));
    }

    #[test]
    fn primeiro_quadro_vazio_vira_o_seguinte() {
        // Como era antes: o quadro lido do jeito comum é todo transparente.
        let old = Pixbuf::from_file(sample("animado-1o-quadro-vazio.gif")).unwrap();
        assert!(!has_visible_pixel(&old));
        // Agora a capa é o 2º quadro (verde).
        let poster = animated_poster(&sample("animado-1o-quadro-vazio.gif")).unwrap();
        assert_eq!((poster.width(), poster.height()), (40, 30));
        let [r, g, b, a] = center(&poster);
        assert_eq!(a, 255);
        assert!(g > 100 && r < 50 && b < 50, "esperado verde, veio {r},{g},{b}");
    }

    #[test]
    fn primeiro_quadro_visivel_fica_igual() {
        // 1º quadro já tem conteúdo: a capa é ele, igual ao de antes.
        let poster = animated_poster(&sample("animado.gif")).unwrap();
        let old = Pixbuf::from_file(sample("animado.gif")).unwrap();
        assert_eq!(center(&poster), center(&old));
        let [r, g, b, _] = center(&poster);
        assert!(r > 200 && g < 50 && b < 50, "esperado vermelho, veio {r},{g},{b}");
    }

    #[test]
    fn capa_reduzida_sem_ampliar() {
        let big = sample("animado-grande-1o-vazio.gif");
        let pb = animated_poster_at(&big, 150).unwrap();
        assert_eq!((pb.width(), pb.height()), (150, 100));
        assert!(has_visible_pixel(&pb));
        let pb = animated_poster_at(&big, 2048).unwrap();
        assert_eq!((pb.width(), pb.height()), (300, 200));
    }

    #[test]
    fn sem_mudanca_quando_nao_ha_o_que_melhorar() {
        // Estático e todo vazio: None, e quem chama faz como antes.
        assert!(animated_poster(&sample("estatico.gif")).is_none());
        assert!(animated_poster(&sample("animado-todo-vazio.gif")).is_none());
        assert!(animated_poster(&sample("nao-existe.gif")).is_none());
    }
}
