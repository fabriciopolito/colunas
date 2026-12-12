//! Testa o processo filho que desenha SVG (o mesmo caminho usado pelo
//! painel, miniaturas, Galeria e Quick Look): o binário de verdade, com os
//! limites de memória/CPU, recebendo o SVG pela entrada padrão.
//!
//! Rodar: `cargo test --test svg_render`

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const FLAG: &str = "--colunas-render-svg";
const LIMIT: Duration = Duration::from_secs(10);

struct Output {
    code: i32,
    elapsed: Duration,
    width: u32,
    height: u32,
    removed: u32,
    pixels: Vec<u8>,
}

impl Output {
    /// (r, g, b, a) do pixel em (x, y).
    fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * self.width + x) * 4) as usize;
        self.pixels[i..i + 4].try_into().unwrap()
    }
}

fn render(svg: &[u8], side: u32) -> Output {
    let start = Instant::now();
    let mut child = Command::new(env!("CARGO_BIN_EXE_colunas"))
        .args([FLAG, &side.to_string(), &side.to_string()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("abrir o processo filho");
    let mut stdin = child.stdin.take().unwrap();
    let input = svg.to_vec();
    // Em outra thread: o filho para de ler quando passa do limite.
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&input);
    });
    let mut stdout = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = stdout.read_to_end(&mut out);
        out
    });
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if start.elapsed() > LIMIT {
            let _ = child.kill();
            panic!("o processo filho travou (mais de {LIMIT:?})");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let elapsed = start.elapsed();
    let _ = writer.join();
    let out = reader.join().unwrap();
    let code = status.code().unwrap_or(-1);
    let mut o = Output { code, elapsed, width: 0, height: 0, removed: 0, pixels: Vec::new() };
    if code == 0 {
        assert_eq!(&out[..4], b"CSVG");
        let num = |i: usize| u32::from_le_bytes(out[4 + i * 4..8 + i * 4].try_into().unwrap());
        o.width = num(2);
        o.height = num(3);
        o.removed = num(4);
        o.pixels = out[24..].to_vec();
        assert_eq!(o.pixels.len(), (o.width * o.height * 4) as usize);
    }
    o
}

fn sample(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/svg_samples").join(name);
    std::fs::read(path).unwrap()
}

/// Pasta temporária só deste teste.
fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("colunas-svg-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn svg_simples_vira_imagem() {
    let o = render(&sample("1-simples.svg"), 256);
    assert_eq!(o.code, 0);
    assert_eq!((o.width, o.height), (256, 256)); // 64x64 ampliado (é vetor)
    assert_eq!(o.removed, 0);
    assert_eq!(o.pixel(5, 5), [0x2a, 0x7a, 0xe2, 255]);
    assert_eq!(o.pixel(128, 128), [255, 255, 255, 255]);
}

#[test]
fn transparente_e_sem_width_height_mantem_proporcao() {
    let o = render(&sample("6-transparente.svg"), 256);
    assert_eq!(o.code, 0);
    assert_eq!((o.width, o.height), (256, 128)); // viewBox 2:1
    assert_eq!(o.pixel(2, 2)[3], 0, "canto deve ser transparente");
    assert_eq!(o.pixel(128, 100), [0, 0, 0, 255]);
}

#[test]
fn hidpi_desenha_na_resolucao_pedida() {
    let o = render(&sample("1-simples.svg"), 512);
    assert_eq!((o.width, o.height), (512, 512));
}

#[test]
fn script_e_referencias_externas_nao_rodam_nem_sao_lidas() {
    // Armadilhas: um servidor TCP local (qualquer conexão é registrada) e um
    // FIFO (quem tentar abrir para ler fica preso, e o filho estouraria o
    // tempo) e um arquivo comum ao lado.
    let dir = temp_dir("externos");
    let fifo = dir.join("armadilha.png");
    let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc_mkfifo(c.as_ptr(), 0o600) }, 0, "criar FIFO");
    std::fs::write(dir.join("vizinho.png"), b"nao deveria ser lido").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let http = format!("http://127.0.0.1:{port}");
    let fifo_uri = format!("file://{}", fifo.display());
    let svg = format!(
        r##"<?xml version="1.0"?>
<?xml-stylesheet href="{http}/estilo.css" type="text/css"?>
<!DOCTYPE svg [ <!ENTITY ext SYSTEM "{fifo_uri}"> ]>
<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="100" height="100" onload="fetch('{http}/onload')">
  <script>fetch('{http}/script')</script>
  <style>@import url({http}/a.css); @font-face {{ font-family: X; src: url({fifo_uri}) }}</style>
  <rect width="100" height="100" fill="#3c9a3c" onclick="fetch('{http}/click')"/>
  <image href="{http}/a.png" width="100" height="100"/>
  <image xlink:href="{fifo_uri}" width="100" height="100"/>
  <image href="{fifo}" width="100" height="100"/>
  <image href="vizinho.png" width="100" height="100"/>
  <use href="{fifo_uri}#x"/>
  <rect width="50" height="50" fill="url({http}/g.svg#g)" style="filter:url({fifo_uri}#f)"/>
  <foreignObject width="100" height="100"><iframe xmlns="http://www.w3.org/1999/xhtml" src="{http}/iframe"/></foreignObject>
</svg>"##,
        fifo = fifo.display()
    );
    // Com a entidade externa usada, é recusado; sem usar, desenha o resto.
    let used = svg.replace("</svg>", "<text>&ext;</text></svg>");
    let o = render(used.as_bytes(), 128);
    assert_eq!(o.code, 5, "entidade externa deve ser recusada");

    let o = render(svg.as_bytes(), 128);
    assert_eq!(o.code, 0);
    assert!(o.removed >= 10, "removidos: {}", o.removed);
    assert!(o.elapsed < Duration::from_secs(5), "{:?}", o.elapsed);
    // Só o que é interno foi desenhado: o verde de fundo, sem nada por cima.
    assert_eq!(o.pixel(100, 100), [0x3c, 0x9a, 0x3c, 255]);
    assert_eq!(o.pixel(10, 10), [0x3c, 0x9a, 0x3c, 255]);
    // Ninguém conectou no servidor.
    match listener.accept() {
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
        other => panic!("houve conexão de rede: {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

extern "C" {
    #[link_name = "mkfifo"]
    fn libc_mkfifo(path: *const std::ffi::c_char, mode: u32) -> i32;
}

#[test]
fn exemplo_com_script_desenha_so_o_interno() {
    let o = render(&sample("2-script-e-externos.svg"), 100);
    assert_eq!(o.code, 0);
    assert!(o.removed > 0);
    assert_eq!(o.pixel(5, 5), [0x3c, 0x9a, 0x3c, 255]);
    assert_eq!(o.pixel(50, 50), [255, 255, 255, 255]);
}

#[test]
fn entidades_e_use_recursivo_nao_travam() {
    let o = render(&sample("3-entidades-e-use-recursivo.svg"), 256);
    assert_ne!(o.code, 0);
    assert!(o.elapsed < Duration::from_secs(3), "{:?}", o.elapsed);

    // <use> exponencial sem entidades: 10^10 cópias se desenhado.
    let mut svg = String::from(r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><defs><rect id="l0" width="1" height="1"/>"#);
    for i in 1..=10 {
        svg.push_str(&format!(r#"<g id="l{i}">"#));
        for _ in 0..10 {
            svg.push_str(&format!(r##"<use href="#l{}"/>"##, i - 1));
        }
        svg.push_str("</g>");
    }
    svg.push_str(r##"</defs><use href="#l10"/></svg>"##);
    let o = render(svg.as_bytes(), 256);
    assert_eq!(o.code, 6, "complexo demais");
    assert!(o.elapsed < Duration::from_secs(3), "{:?}", o.elapsed);
}

#[test]
fn svg_invalido_e_recusado() {
    let o = render(&sample("4-invalido.svg"), 256);
    assert_eq!(o.code, 4);
    let o = render(b"\x00\x01lixo binario", 256);
    assert_eq!(o.code, 4);
}

#[test]
fn svg_grande_demais_e_recusado() {
    let mut svg = String::from(r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10">"#);
    while svg.len() <= 8 * 1024 * 1024 {
        svg.push_str(r#"<rect width="1" height="1"/>"#);
    }
    svg.push_str("</svg>");
    let o = render(svg.as_bytes(), 256);
    assert_eq!(o.code, 3);
}

#[test]
fn dimensoes_enormes_sao_desenhadas_no_tamanho_pedido() {
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="1000000" height="500000"><rect width="1000000" height="500000" fill="#808080"/></svg>"##;
    let o = render(svg, 256);
    assert_eq!(o.code, 0);
    assert_eq!((o.width, o.height), (256, 128));
}
