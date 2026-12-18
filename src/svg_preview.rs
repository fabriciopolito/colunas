//! SVG como imagem (painel de pré-visualização, miniaturas, Galeria e
//! Quick Look), com segurança acima de tudo.
//!
//! Um SVG é um documento XML que pode trazer script, eventos (`on*`),
//! `foreignObject`, folhas de estilo e imagens de outros arquivos ou da
//! rede, entidades XML que se multiplicam e `<use>` em ciclo. Por isso:
//!
//! 1. **Nada roda dentro do Colunas.** O desenho acontece num processo
//!    filho (o próprio programa, chamado com [`CHILD_FLAG`]), com limite de
//!    memória e de CPU, sem core dump, e com prazo de [`RENDER_TIMEOUT`]:
//!    passou do prazo ou a seleção mudou, o processo é encerrado. Se o
//!    filho travar ou cair, o painel só mostra o código.
//! 2. **O filho recebe os bytes pela entrada padrão, não o caminho.** O
//!    librsvg (pelo carregador SVG do gdk-pixbuf) desenha sem "endereço
//!    base", e assim recusa qualquer referência que não seja `data:`:
//!    nenhum arquivo é lido e nada é buscado na rede. Sem webview, sem
//!    motor de navegador, sem JavaScript.
//! 3. **Antes de desenhar, o SVG é limpo** ([`prepare`]): o DOCTYPE sai
//!    (só entidades internas simples são expandidas, com teto de tamanho;
//!    entidades externas nunca), o XML é lido com `roxmltree` sem DTD e com
//!    teto de nós, e saem script, `foreignObject`, animações, instruções de
//!    processamento (`<?xml-stylesheet?>`), atributos `on*`, `xml:base`,
//!    `href` que não aponte para dentro do próprio arquivo, `url(...)`
//!    externos e CSS com `@import`/`@font-face`/escapes. Referências em
//!    ciclo ou que multiplicam o desenho além de [`MAX_INSTANCES`] fazem o
//!    SVG ser recusado.
//!
//! Recusado ou com falha, quem chamou mostra o código (painel) ou o ícone.

use std::borrow::Cow;
use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::io::{Read, Write};
use std::ops::Range;
use std::time::Duration;

use gtk::gdk_pixbuf::{Colorspace, Pixbuf, PixbufLoader};
use gtk::prelude::*;
use gtk::{gio, glib};

/// Maior arquivo aceito para desenhar (compactado ou não).
pub const MAX_SOURCE_BYTES: usize = 8 * 1024 * 1024;
/// Maior XML aceito depois de descompactar `.svgz` ou expandir entidades.
const MAX_XML_BYTES: usize = 8 * 1024 * 1024;
/// Teto de nós do XML (elementos, textos, comentários).
const MAX_NODES: u32 = 300_000;
/// Teto de entidades declaradas no DOCTYPE.
const MAX_ENTITIES: usize = 256;
/// Teto de elementos desenhados contando cada `<use>`/referência como uma
/// cópia do que ela aponta (protege contra o "billion laughs" de `<use>`).
const MAX_INSTANCES: u64 = 500_000;
/// Maior lado (em pixels do dispositivo) da imagem desenhada.
pub const MAX_RENDER_SIDE: i32 = 4096;
/// Tempo máximo para o processo filho ler, limpar e desenhar.
const RENDER_TIMEOUT: Duration = Duration::from_secs(5);
/// Argumento (oculto) que faz o programa só desenhar um SVG e sair.
const CHILD_FLAG: &str = "--colunas-render-svg";
/// Limites do processo filho.
const CHILD_MEMORY_BYTES: u64 = 1024 * 1024 * 1024;
const CHILD_CPU_SECONDS: u64 = 10;
/// Cabeçalho da resposta do filho: "CSVG" + 5 números u32 (LE).
const MAGIC: &[u8; 4] = b"CSVG";
const HEADER_LEN: usize = 4 + 5 * 4;

const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";

/// Elementos removidos inteiros (com tudo dentro). Comparados sem
/// diferenciar maiúsculas e em qualquer namespace.
const DROP_ELEMENTS: &[&str] = &[
    "script",
    "foreignObject",
    "handler",
    "listener",
    "iframe",
    "embed",
    "object",
    "audio",
    "video",
    "canvas",
    "include", // XInclude
    "animate",
    "animateColor",
    "animateMotion",
    "animateTransform",
    "set",
    "discard",
    "color-profile",
    "font-face-uri",
    "cursor",
];

/// Imagens embutidas aceitas em `<image>`/`<feImage>` (nada de SVG dentro
/// de SVG: ele não passaria pela limpeza).
const DATA_IMAGES: &[&str] = &[
    "data:image/png",
    "data:image/jpeg",
    "data:image/jpg",
    "data:image/gif",
    "data:image/webp",
];

/// Por que o SVG não virou imagem.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    TooBig,
    Invalid,
    Entities,
    TooComplex,
    NoRenderer,
    Failed,
    TimedOut,
    Cancelled,
}

impl Refusal {
    fn exit_code(self) -> i32 {
        match self {
            Refusal::TooBig => 3,
            Refusal::Invalid => 4,
            Refusal::Entities => 5,
            Refusal::TooComplex => 6,
            Refusal::NoRenderer => 10,
            _ => 11,
        }
    }

    fn from_exit_code(code: i32) -> Self {
        match code {
            3 => Refusal::TooBig,
            4 => Refusal::Invalid,
            5 => Refusal::Entities,
            6 => Refusal::TooComplex,
            10 => Refusal::NoRenderer,
            _ => Refusal::Failed,
        }
    }

    /// Aviso curto para o painel.
    pub fn message(self) -> &'static str {
        match self {
            Refusal::TooBig => tr!("SVG grande demais para mostrar como imagem."),
            Refusal::Invalid => tr!("O SVG tem erros e não pôde ser mostrado como imagem."),
            Refusal::Entities => tr!("O SVG usa entidades XML não permitidas."),
            Refusal::TooComplex => tr!("O SVG é complexo demais (referências demais ou em ciclo)."),
            Refusal::NoRenderer => tr!("O suporte a SVG (librsvg) não está instalado."),
            Refusal::TimedOut => tr!("O SVG demorou demais para ser desenhado."),
            Refusal::Failed | Refusal::Cancelled => tr!("Não foi possível desenhar o SVG."),
        }
    }
}

// ----------------------------------------------------------------------
// Tipo e preferência da sessão
// ----------------------------------------------------------------------

/// Tipo MIME de SVG (comum ou compactado).
pub fn is_svg_type(content_type: &str) -> bool {
    matches!(content_type, "image/svg+xml" | "image/svg+xml-compressed")
}

/// SVG pelo tipo ou pela extensão (.svg, .svgz).
pub fn is_svg(content_type: &str, name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    is_svg_type(content_type) || name.ends_with(".svg") || name.ends_with(".svgz")
}

thread_local! {
    /// Última escolha "Imagem"/"Código" no painel (só durante a sessão).
    static PREFERS_CODE: Cell<bool> = const { Cell::new(false) };
}

pub fn prefers_code() -> bool {
    PREFERS_CODE.with(|c| c.get())
}

pub fn set_prefers_code(code: bool) {
    PREFERS_CODE.with(|c| c.set(code));
}

// ----------------------------------------------------------------------
// Leitura
// ----------------------------------------------------------------------

/// Lê até `cap` bytes do arquivo. Devolve (bytes, passou_do_teto).
pub async fn read_capped(file: &gio::File, cap: usize) -> Result<(Vec<u8>, bool), glib::Error> {
    let stream = file.read_future(glib::Priority::DEFAULT).await?;
    let mut out = Vec::new();
    let mut over = false;
    loop {
        let chunk = stream.read_bytes_future(64 * 1024, glib::Priority::DEFAULT).await?;
        if chunk.is_empty() {
            break;
        }
        out.extend_from_slice(&chunk);
        if out.len() > cap {
            out.truncate(cap);
            over = true;
            break;
        }
    }
    let _ = stream.close_future(glib::Priority::DEFAULT).await;
    Ok((out, over))
}

fn is_gzip(data: &[u8]) -> bool {
    data.starts_with(&[0x1f, 0x8b])
}

/// Começo do código-fonte para o visualizador de texto (descompacta
/// `.svgz`). Devolve (bytes, há_mais).
pub fn source_text(raw: &[u8], max: usize) -> (Vec<u8>, bool) {
    if is_gzip(raw) {
        let mut out = Vec::new();
        let mut decoder = flate2::read::MultiGzDecoder::new(raw).take(max as u64 + 1);
        // Com erro no meio, fica o que já saiu (read_to_end guarda).
        let _ = decoder.read_to_end(&mut out);
        let more = out.len() > max;
        out.truncate(max);
        (out, more)
    } else {
        let n = raw.len().min(max);
        (raw[..n].to_vec(), raw.len() > max)
    }
}

// ----------------------------------------------------------------------
// Limpeza (roda no processo filho)
// ----------------------------------------------------------------------

/// SVG limpo, pronto para o librsvg.
#[derive(Debug)]
pub struct Prepared {
    pub xml: String,
    /// Quantos trechos (elementos, atributos, instruções) foram retirados.
    pub removed: usize,
}

/// Confere limites e limpa o SVG. Função pura (testável sem GTK).
pub fn prepare(raw: &[u8]) -> Result<Prepared, Refusal> {
    if raw.len() > MAX_SOURCE_BYTES {
        return Err(Refusal::TooBig);
    }
    let data: Cow<[u8]> = if is_gzip(raw) {
        let mut out = Vec::new();
        let mut decoder = flate2::read::MultiGzDecoder::new(raw).take(MAX_XML_BYTES as u64 + 1);
        decoder.read_to_end(&mut out).map_err(|_| Refusal::Invalid)?;
        if out.len() > MAX_XML_BYTES {
            return Err(Refusal::TooBig);
        }
        Cow::Owned(out)
    } else {
        Cow::Borrowed(raw)
    };
    let data: &[u8] = data.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&data);
    let text = std::str::from_utf8(data).map_err(|_| Refusal::Invalid)?;
    let text = strip_xml_declaration(text);
    let text = expand_doctype(text)?;
    sanitize(&text)
}

/// Tira a declaração `<?xml ...?>` (o resultado é sempre UTF-8).
fn strip_xml_declaration(text: &str) -> &str {
    if let Some(rest) = text.strip_prefix("<?xml") {
        if rest.starts_with(|c: char| c.is_ascii_whitespace()) {
            if let Some(end) = rest.find("?>") {
                return &rest[end + 2..];
            }
        }
    }
    text
}

fn is_entity_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b':' | b'-' | b'.')
}

/// Pula um texto entre aspas (simples ou duplas) que começa em `i`.
fn skip_quoted(bytes: &[u8], i: usize) -> Result<usize, Refusal> {
    let quote = bytes[i];
    bytes[i + 1..]
        .iter()
        .position(|&b| b == quote)
        .map(|p| i + 1 + p + 1)
        .ok_or(Refusal::Invalid)
}

/// Pula uma declaração `<!...>` respeitando aspas.
fn skip_declaration(bytes: &[u8], mut i: usize) -> Result<usize, Refusal> {
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => i = skip_quoted(bytes, i)?,
            b'>' => return Ok(i + 1),
            _ => i += 1,
        }
    }
    Err(Refusal::Invalid)
}

fn skip_until(text: &str, from: usize, end: &str) -> Result<usize, Refusal> {
    text[from..]
        .find(end)
        .map(|p| from + p + end.len())
        .ok_or(Refusal::Invalid)
}

/// Lê `<!ENTITY ...>` em `i`. Só uma entidade geral, interna e simples
/// (valor sem `&`, `%` nem `<`) é aceita; as outras ficam sem definição e
/// qualquer uso delas faz o SVG ser recusado.
fn parse_entity(bytes: &[u8], i: usize) -> Result<(usize, Option<(String, String)>), Refusal> {
    let mut j = i + "<!ENTITY".len();
    let ws = |j: &mut usize| {
        while *j < bytes.len() && bytes[*j].is_ascii_whitespace() {
            *j += 1;
        }
    };
    ws(&mut j);
    if bytes.get(j) == Some(&b'%') {
        // Entidade de parâmetro: nunca usada.
        return Ok((skip_declaration(bytes, i)?, None));
    }
    let name_start = j;
    while j < bytes.len() && is_entity_name_byte(bytes[j]) {
        j += 1;
    }
    if j == name_start {
        return Err(Refusal::Invalid);
    }
    let name = String::from_utf8_lossy(&bytes[name_start..j]).into_owned();
    ws(&mut j);
    match bytes.get(j) {
        Some(b'"') | Some(b'\'') => {
            let end = skip_quoted(bytes, j)?;
            let value = &bytes[j + 1..end - 1];
            let mut k = end;
            ws(&mut k);
            if bytes.get(k) != Some(&b'>') {
                // NDATA ou lixo: ignora.
                return Ok((skip_declaration(bytes, i)?, None));
            }
            let simple = !value.iter().any(|b| matches!(b, b'&' | b'%' | b'<'));
            let predefined = matches!(name.as_str(), "amp" | "lt" | "gt" | "quot" | "apos");
            if !simple || predefined {
                return Ok((k + 1, None));
            }
            let value = String::from_utf8_lossy(value)
                .replace('"', "&quot;")
                .replace('\'', "&apos;");
            Ok((k + 1, Some((name, value))))
        }
        // SYSTEM/PUBLIC: entidade externa, nunca lida.
        _ => Ok((skip_declaration(bytes, i)?, None)),
    }
}

/// Tira o DOCTYPE. Entidades internas simples são expandidas no texto
/// (com teto de tamanho); as demais declarações somem.
fn expand_doctype(text: &str) -> Result<Cow<'_, str>, Refusal> {
    let bytes = text.as_bytes();
    let len = bytes.len();
    // Prólogo: espaços, comentários e instruções antes do DOCTYPE.
    let mut i = 0;
    loop {
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if text[i..].starts_with("<!--") {
            i = skip_until(text, i + 4, "-->")?;
        } else if text[i..].starts_with("<?") {
            i = skip_until(text, i + 2, "?>")?;
        } else {
            break;
        }
    }
    if !text[i..].starts_with("<!DOCTYPE") {
        return Ok(Cow::Borrowed(text));
    }
    let start = i;
    i += "<!DOCTYPE".len();
    let mut entities: HashMap<String, String> = HashMap::new();
    let mut in_subset = false;
    loop {
        if i >= len {
            return Err(Refusal::Invalid);
        }
        match bytes[i] {
            b'"' | b'\'' => i = skip_quoted(bytes, i)?,
            b'[' if !in_subset => {
                in_subset = true;
                i += 1;
            }
            b']' if in_subset => {
                in_subset = false;
                i += 1;
            }
            b'>' if !in_subset => {
                i += 1;
                break;
            }
            b'<' if in_subset => {
                if text[i..].starts_with("<!--") {
                    i = skip_until(text, i + 4, "-->")?;
                } else if text[i..].starts_with("<?") {
                    i = skip_until(text, i + 2, "?>")?;
                } else if text[i..].starts_with("<!ENTITY") {
                    let (end, entity) = parse_entity(bytes, i)?;
                    if let Some((name, value)) = entity {
                        if entities.len() >= MAX_ENTITIES {
                            return Err(Refusal::Entities);
                        }
                        entities.entry(name).or_insert(value);
                    }
                    i = end;
                } else if text[i..].starts_with("<!") {
                    i = skip_declaration(bytes, i)?;
                } else {
                    return Err(Refusal::Invalid);
                }
            }
            _ => i += 1,
        }
    }

    let mut out = String::with_capacity(text.len());
    out.push_str(&text[..start]);
    let mut rest = &text[i..];
    while let Some(p) = rest.find('&') {
        out.push_str(&rest[..p]);
        let after = &rest[p + 1..];
        let name_len = after.bytes().take(64).take_while(|&b| is_entity_name_byte(b)).count();
        let value = (name_len > 0 && after.as_bytes().get(name_len) == Some(&b';'))
            .then(|| entities.get(&after[..name_len]))
            .flatten();
        match value {
            Some(value) => {
                out.push_str(value);
                rest = &after[name_len + 1..];
            }
            None => {
                out.push('&');
                rest = after;
            }
        }
        if out.len() > MAX_XML_BYTES {
            return Err(Refusal::Entities);
        }
    }
    out.push_str(rest);
    if out.len() > MAX_XML_BYTES {
        return Err(Refusal::Entities);
    }
    Ok(Cow::Owned(out))
}

fn starts_with_ci(s: &str, prefix: &str) -> bool {
    s.len() >= prefix.len() && s.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
}

/// `href` aceito: só para dentro do próprio arquivo (`#id`) ou, em
/// imagens, um bitmap embutido.
fn href_is_safe(value: &str, element: &str) -> bool {
    let v = value.trim();
    if v.starts_with('#') {
        return true;
    }
    let is_image = element.eq_ignore_ascii_case("image") || element.eq_ignore_ascii_case("feImage");
    is_image && DATA_IMAGES.iter().any(|p| starts_with_ci(v, p))
}

/// Alvos de `url(...)`, já sem espaços e aspas.
fn url_targets(css: &str) -> Vec<&str> {
    let lower = css.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(p) = lower[from..].find("url(") {
        let start = from + p + 4;
        let inner = css[start..].trim_start_matches(|c: char| c.is_ascii_whitespace() || c == '"' || c == '\'');
        let end = inner
            .find(|c: char| c == ')' || c == '"' || c == '\'' || c.is_ascii_whitespace())
            .unwrap_or(inner.len());
        out.push(&inner[..end]);
        from = start;
    }
    out
}

/// CSS aceito: sem regras `@` (`@import`, `@font-face`...), sem escapes
/// (que disfarçariam um `url(`) e com todo `url()` interno.
fn css_is_safe(css: &str) -> bool {
    !css.contains('\\') && !css.contains('@') && url_targets(css).iter().all(|t| t.starts_with('#'))
}

fn internal_refs(css: &str, out: &mut Vec<String>) {
    for target in url_targets(css) {
        if let Some(id) = target.strip_prefix('#') {
            out.push(id.to_string());
        }
    }
}

fn map_parse_error(e: roxmltree::Error) -> Refusal {
    use roxmltree::Error as E;
    match e {
        E::NodesLimitReached | E::AttributesLimitReached | E::NamespacesLimitReached => Refusal::TooComplex,
        E::UnknownEntityReference(..) | E::EntityReferenceLoop(..) | E::MalformedEntityReference(..) | E::DtdDetected => {
            Refusal::Entities
        }
        _ => Refusal::Invalid,
    }
}

fn parse(text: &str) -> Result<roxmltree::Document<'_>, Refusal> {
    let options = roxmltree::ParsingOptions {
        allow_dtd: false,
        nodes_limit: MAX_NODES,
        ..Default::default()
    };
    roxmltree::Document::parse_with_options(text, options).map_err(map_parse_error)
}

/// Remove o que não pode chegar ao librsvg e confere a complexidade.
fn sanitize(text: &str) -> Result<Prepared, Refusal> {
    let doc = parse(text)?;
    if doc.root_element().tag_name().name() != "svg" {
        return Err(Refusal::Invalid);
    }
    let count = doc.root().descendants().count();
    // Trechos a trocar: (onde, pelo quê). Quase sempre por nada.
    let mut cut: Vec<(Range<usize>, &'static str)> = Vec::new();
    let mut kept = vec![false; count];
    let mut refs: Vec<Vec<String>> = vec![Vec::new(); count];
    let mut ids: HashMap<String, usize> = HashMap::new();

    // Percurso sem recursão (arquivos muito aninhados não estouram a pilha).
    let mut stack = vec![doc.root()];
    while let Some(node) = stack.pop() {
        if node.is_pi() {
            cut.push((node.range(), ""));
            continue;
        }
        if node.is_element() {
            let idx = node.id().get_usize();
            let name = node.tag_name().name();
            if DROP_ELEMENTS.iter().any(|d| d.eq_ignore_ascii_case(name)) {
                cut.push((node.range(), ""));
                continue;
            }
            if name.eq_ignore_ascii_case("style") {
                let css: String = node.children().filter_map(|c| c.text()).collect();
                if !css_is_safe(&css) {
                    cut.push((node.range(), ""));
                    continue;
                }
                internal_refs(&css, &mut refs[idx]);
            }
            kept[idx] = true;
            for attr in node.attributes() {
                let local = attr.name();
                let value = attr.value();
                let drop = if starts_with_ci(local, "on") {
                    true
                } else if local == "base" && attr.namespace() == Some(XML_NS) {
                    true
                } else if local.eq_ignore_ascii_case("href") {
                    let safe = href_is_safe(value, name);
                    if let (true, Some(id)) = (safe, value.trim().strip_prefix('#')) {
                        refs[idx].push(id.to_string());
                    }
                    !safe
                } else if local.eq_ignore_ascii_case("src") || value.contains('\\') {
                    true
                } else {
                    !css_is_safe(value) && (local.eq_ignore_ascii_case("style") || value.to_ascii_lowercase().contains("url("))
                };
                if drop && (local == "fill" || local == "stroke") {
                    // Pintura externa vira "sem pintura" (sem o atributo, o
                    // padrão do SVG seria preto).
                    cut.push((attr.range_value(), "none"));
                } else if drop {
                    cut.push((attr.range(), ""));
                } else if local != "href" {
                    internal_refs(value, &mut refs[idx]);
                }
            }
            if let Some(id) = node.attribute("id") {
                ids.entry(id.to_string()).or_insert(idx);
            }
        }
        for child in node.children() {
            stack.push(child);
        }
    }

    check_complexity(&doc, &kept, &refs, &ids)?;

    // Recorta os trechos (os de dentro de um trecho já cortado somem junto).
    cut.sort_by_key(|(r, _)| (r.start, std::cmp::Reverse(r.end)));
    let mut xml = String::with_capacity(text.len());
    let mut pos = 0;
    let mut removed = 0;
    for (r, with) in cut {
        if r.start < pos {
            continue; // dentro de um trecho já cortado
        }
        xml.push_str(&text[pos..r.start]);
        xml.push_str(with);
        pos = r.end;
        removed += 1;
    }
    xml.push_str(&text[pos..]);

    // Garantia: o resultado continua um XML válido.
    parse(&xml)?;
    Ok(Prepared { xml, removed })
}

/// Peso de cada elemento = 1 + filhos + o peso de tudo o que ele referencia
/// (`href="#id"`, `url(#id)`). Ciclo ou peso acima de [`MAX_INSTANCES`]:
/// recusa. Busca em profundidade sem recursão, O(nós + referências).
fn check_complexity(
    doc: &roxmltree::Document,
    kept: &[bool],
    refs: &[Vec<String>],
    ids: &HashMap<String, usize>,
) -> Result<(), Refusal> {
    const WHITE: u8 = 0;
    const GRAY: u8 = 1;
    const BLACK: u8 = 2;
    let count = kept.len();
    let mut state = vec![WHITE; count];
    let mut weight = vec![0u64; count];
    let deps = |i: usize| -> Vec<usize> {
        let node = doc.get_node(roxmltree::NodeId::new(i as u32)).expect("nó existe");
        let mut out: Vec<usize> = node
            .children()
            .filter(|c| c.is_element())
            .map(|c| c.id().get_usize())
            .filter(|&c| kept[c])
            .collect();
        out.extend(refs[i].iter().filter_map(|id| ids.get(id).copied()));
        out
    };
    let root = doc.root_element().id().get_usize();
    let mut stack = vec![(root, false)];
    while let Some((i, expanded)) = stack.pop() {
        if expanded {
            let mut w: u64 = 1;
            for d in deps(i) {
                w = w.saturating_add(weight[d]);
            }
            if w > MAX_INSTANCES {
                return Err(Refusal::TooComplex);
            }
            weight[i] = w;
            state[i] = BLACK;
            continue;
        }
        match state[i] {
            BLACK => continue,
            GRAY => return Err(Refusal::TooComplex),
            _ => {}
        }
        state[i] = GRAY;
        stack.push((i, true));
        for d in deps(i) {
            match state[d] {
                GRAY => return Err(Refusal::TooComplex), // ciclo
                WHITE => stack.push((d, false)),
                _ => {}
            }
        }
    }
    Ok(())
}

// ----------------------------------------------------------------------
// Processo filho
// ----------------------------------------------------------------------

/// Chamado no começo de `main`: se o programa foi aberto como processo
/// filho de desenho, desenha e devolve o código de saída.
pub fn child_main_if_requested() -> Option<i32> {
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    if args.get(1).map(|a| a.as_os_str()) != Some(OsStr::new(CHILD_FLAG)) {
        return None;
    }
    let side = |i: usize| -> i32 {
        args.get(i)
            .and_then(|a| a.to_str())
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or(256)
            .clamp(1, MAX_RENDER_SIDE)
    };
    let (max_w, max_h) = (side(2), side(3));
    Some(match child_render(max_w, max_h) {
        Ok(()) => 0,
        Err(r) => r.exit_code(),
    })
}

fn limit_resources() {
    limit_child_resources(CHILD_MEMORY_BYTES, CHILD_CPU_SECONDS);
}

/// Limites de um processo filho (também o que lê arquivos comprimidos):
/// memória, CPU e sem core dump.
pub(crate) fn limit_child_resources(memory: u64, cpu_seconds: u64) {
    let set = |resource, soft: u64, hard: u64| {
        let lim = libc::rlimit { rlim_cur: soft as libc::rlim_t, rlim_max: hard as libc::rlim_t };
        // SAFETY: setrlimit só lê a estrutura passada.
        unsafe {
            libc::setrlimit(resource, &lim);
        }
    };
    set(libc::RLIMIT_AS, memory, memory);
    set(libc::RLIMIT_CPU, cpu_seconds, cpu_seconds + 1);
    set(libc::RLIMIT_CORE, 0, 0);
}

/// Tamanho que cabe em `max_w` x `max_h` mantendo a proporção (amplia
/// também: é vetor).
fn fit_box(w: i32, h: i32, max_w: i32, max_h: i32) -> (i32, i32) {
    let scale = (max_w as f64 / w.max(1) as f64).min(max_h as f64 / h.max(1) as f64);
    let nw = ((w as f64 * scale).round() as i32).clamp(1, max_w);
    let nh = ((h as f64 * scale).round() as i32).clamp(1, max_h);
    (nw, nh)
}

fn child_render(max_w: i32, max_h: i32) -> Result<(), Refusal> {
    limit_resources();
    let mut raw = Vec::new();
    std::io::stdin()
        .lock()
        .take(MAX_SOURCE_BYTES as u64 + 1)
        .read_to_end(&mut raw)
        .map_err(|_| Refusal::Failed)?;
    let prepared = prepare(&raw)?;
    drop(raw);

    let loader = PixbufLoader::with_type("svg").map_err(|_| Refusal::NoRenderer)?;
    let intrinsic = std::rc::Rc::new(Cell::new((0, 0)));
    let seen = intrinsic.clone();
    loader.connect_size_prepared(move |loader, w, h| {
        seen.set((w, h));
        if w > 0 && h > 0 {
            let (nw, nh) = fit_box(w, h, max_w, max_h);
            loader.set_size(nw, nh);
        }
    });
    let wrote = loader.write(prepared.xml.as_bytes());
    let closed = loader.close();
    wrote.and(closed).map_err(|_| Refusal::Failed)?;
    let pixbuf = loader.pixbuf().ok_or(Refusal::Failed)?;
    let pixbuf = if pixbuf.has_alpha() {
        pixbuf
    } else {
        pixbuf.add_alpha(false, 0, 0, 0).map_err(|_| Refusal::Failed)?
    };
    let (w, h) = (pixbuf.width(), pixbuf.height());
    if pixbuf.colorspace() != Colorspace::Rgb
        || pixbuf.bits_per_sample() != 8
        || pixbuf.n_channels() != 4
        || !(1..=MAX_RENDER_SIDE).contains(&w)
        || !(1..=MAX_RENDER_SIDE).contains(&h)
    {
        return Err(Refusal::Failed);
    }
    let (iw, ih) = intrinsic.get();
    let bytes = pixbuf.read_pixel_bytes();
    let stride = pixbuf.rowstride() as usize;
    let row = w as usize * 4;

    let mut out = Vec::with_capacity(HEADER_LEN + row * h as usize);
    out.extend_from_slice(MAGIC);
    for n in [iw.max(0) as u32, ih.max(0) as u32, w as u32, h as u32, prepared.removed as u32] {
        out.extend_from_slice(&n.to_le_bytes());
    }
    for y in 0..h as usize {
        let start = y * stride;
        out.extend_from_slice(bytes.get(start..start + row).ok_or(Refusal::Failed)?);
    }
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(&out).map_err(|_| Refusal::Failed)?;
    stdout.flush().map_err(|_| Refusal::Failed)?;
    Ok(())
}

// ----------------------------------------------------------------------
// Lado do Colunas
// ----------------------------------------------------------------------

/// Resultado do desenho.
pub struct Rendered {
    pub pixbuf: Pixbuf,
    /// Tamanho próprio do SVG (width/height ou viewBox), em pixels CSS.
    pub intrinsic: (i32, i32),
    /// Trechos ativos ou externos que a limpeza tirou.
    pub removed: u32,
}

/// Imagem crua vinda do filho, conferida campo a campo.
#[derive(Debug, PartialEq)]
struct Output<'a> {
    intrinsic: (i32, i32),
    width: i32,
    height: i32,
    removed: u32,
    pixels: &'a [u8],
}

fn parse_output(data: &[u8], max_w: i32, max_h: i32) -> Option<Output<'_>> {
    if data.len() < HEADER_LEN || &data[..4] != MAGIC {
        return None;
    }
    let num = |i: usize| u32::from_le_bytes(data[4 + i * 4..8 + i * 4].try_into().unwrap());
    let (iw, ih, w, h, removed) = (num(0), num(1), num(2), num(3), num(4));
    if w == 0 || h == 0 || w > max_w as u32 || h > max_h as u32 {
        return None;
    }
    let expected = (w as usize).checked_mul(h as usize)?.checked_mul(4)?.checked_add(HEADER_LEN)?;
    if data.len() != expected {
        return None;
    }
    Some(Output {
        intrinsic: (iw.min(i32::MAX as u32) as i32, ih.min(i32::MAX as u32) as i32),
        width: w as i32,
        height: h as i32,
        removed,
        pixels: &data[HEADER_LEN..],
    })
}

/// Desenha o SVG (bytes crus do arquivo, até [`MAX_SOURCE_BYTES`]) para
/// caber em `max_w` x `max_h` pixels do dispositivo, num processo filho.
/// `cancel` encerra o filho (ex.: a seleção mudou).
pub async fn render(
    raw: Vec<u8>,
    max_w: i32,
    max_h: i32,
    cancel: Option<gio::Cancellable>,
) -> Result<Rendered, Refusal> {
    if raw.len() > MAX_SOURCE_BYTES {
        return Err(Refusal::TooBig);
    }
    let (max_w, max_h) = (max_w.clamp(1, MAX_RENDER_SIDE), max_h.clamp(1, MAX_RENDER_SIDE));
    let (w, h) = (max_w.to_string(), max_h.to_string());
    // /proc/self/exe: o mesmo programa, mesmo que o arquivo tenha sido
    // trocado por uma atualização enquanto ele roda.
    let argv = [OsStr::new("/proc/self/exe"), OsStr::new(CHILD_FLAG), OsStr::new(&w), OsStr::new(&h)];
    let flags = gio::SubprocessFlags::STDIN_PIPE
        | gio::SubprocessFlags::STDOUT_PIPE
        | gio::SubprocessFlags::STDERR_SILENCE;
    let process = gio::Subprocess::newv(&argv, flags).map_err(|_| Refusal::Failed)?;
    let input = glib::Bytes::from_owned(raw);
    let work = {
        let process = process.clone();
        async move {
            let (out, _) = process.communicate_future(Some(&input)).await.ok()?;
            process.wait_future().await.ok()?;
            out
        }
    };
    let timed = glib::future_with_timeout(RENDER_TIMEOUT, work);
    let outcome = match cancel {
        Some(c) => gio::CancellableFuture::new(timed, c).await.map_err(|_| Refusal::Cancelled),
        None => Ok(timed.await),
    };
    let out = match outcome {
        Err(r) => {
            process.force_exit();
            return Err(r);
        }
        Ok(Err(_)) => {
            process.force_exit();
            return Err(Refusal::TimedOut);
        }
        Ok(Ok(None)) => {
            process.force_exit();
            return Err(Refusal::Failed);
        }
        Ok(Ok(Some(out))) => out,
    };
    if !process.has_exited() {
        // Morto por sinal (memória, CPU, falha do librsvg).
        return Err(Refusal::Failed);
    }
    if process.exit_status() != 0 {
        return Err(Refusal::from_exit_code(process.exit_status()));
    }
    let o = parse_output(&out, max_w, max_h).ok_or(Refusal::Failed)?;
    let pixbuf = Pixbuf::from_bytes(
        &glib::Bytes::from(o.pixels),
        Colorspace::Rgb,
        true,
        8,
        o.width,
        o.height,
        o.width * 4,
    );
    Ok(Rendered { pixbuf, intrinsic: o.intrinsic, removed: o.removed })
}

/// Lê o arquivo e desenha (miniaturas, Galeria, Quick Look).
pub async fn render_file(
    file: &gio::File,
    max_w: i32,
    max_h: i32,
    cancel: Option<gio::Cancellable>,
) -> Result<Rendered, Refusal> {
    let (raw, over) = read_capped(file, MAX_SOURCE_BYTES).await.map_err(|_| Refusal::Failed)?;
    if over {
        return Err(Refusal::TooBig);
    }
    render(raw, max_w, max_h, cancel).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean(svg: &str) -> String {
        prepare(svg.as_bytes()).expect("deveria ser aceito").xml
    }

    const SIMPLE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10" fill="#c00"/></svg>"##;

    #[test]
    fn svg_simples_passa_intacto() {
        let p = prepare(SIMPLE.as_bytes()).unwrap();
        assert_eq!(p.xml, SIMPLE);
        assert_eq!(p.removed, 0);
    }

    #[test]
    fn tira_script_eventos_foreignobject_e_referencias_externas() {
        let svg = r##"<?xml version="1.0"?>
<?xml-stylesheet href="file:///etc/passwd" type="text/css"?>
<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" onload="alert(1)" xml:base="http://evil.example/">
  <script>alert(1)</script>
  <SCRIPT>alert(2)</SCRIPT>
  <foreignObject><iframe xmlns="http://www.w3.org/1999/xhtml" src="http://evil.example/"/></foreignObject>
  <image href="http://evil.example/a.png" width="5" height="5"/>
  <image xlink:href="file:///etc/passwd" width="5" height="5"/>
  <image href="../segredo.png" width="5" height="5"/>
  <image href="data:image/svg+xml;base64,PHN2Zz48L3N2Zz4=" width="5" height="5"/>
  <image href="data:image/png;base64,iVBORw0KGgo=" width="5" height="5"/>
  <use href="arquivo.svg#x"/>
  <rect id="r" width="1" height="1" onclick="x()" ONMOUSEOVER="y()" fill="url(http://evil.example/f.svg#g)"/>
  <rect style="fill:url('file:///etc/passwd#a')" width="1" height="1"/>
  <rect fill="u\72l(http://evil.example/x)" width="1" height="1"/>
  <style>@import url(http://evil.example/a.css); rect { fill: red }</style>
  <style>@font-face { font-family: X; src: url(http://evil.example/f.woff) }</style>
  <use href="#r"/>
  <a xlink:href="javascript:alert(1)"><circle r="1"/></a>
  <set attributeName="href" to="http://evil.example/"/>
  <xi:include xmlns:xi="http://www.w3.org/2001/XInclude" href="/etc/passwd" parse="text"/>
</svg>"##;
        let out = clean(svg);
        for bad in [
            "script", "SCRIPT", "alert", "foreignObject", "iframe", "evil.example", "/etc/passwd",
            "segredo", "arquivo.svg", "onclick", "ONMOUSEOVER", "onload", "xml:base", "@import",
            "@font-face", "javascript", "<set", "include", "image/svg+xml", "\\72",
        ] {
            assert!(!out.contains(bad), "sobrou {bad:?} em:\n{out}");
        }
        // O que é interno ou embutido continua.
        assert!(out.contains(r##"<use href="#r"/>"##), "{out}");
        assert!(out.contains("data:image/png;base64"), "{out}");
        assert!(out.contains("<circle"), "{out}");
    }

    #[test]
    fn pintura_externa_vira_none() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg"><rect fill="url(http://evil.example/g#a)" stroke="url('file:///x#b')" filter="url(http://evil.example/f#c)" width="1" height="1"/></svg>"##;
        let out = clean(svg);
        assert!(out.contains(r#"fill="none""#) && out.contains(r#"stroke="none""#), "{out}");
        assert!(!out.contains("evil") && !out.contains("filter"), "{out}");
    }

    #[test]
    fn referencias_disfarcadas_com_char_refs_saem() {
        // &#104; = "h": o valor real é "http://...", não "#...".
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg"><image href="&#104;ttp://evil.example/a.png"/><image href=" &#35;ok"/></svg>"##;
        let out = clean(svg);
        assert!(!out.contains("evil"), "{out}");
        assert!(out.contains("&#35;ok"), "{out}");
    }

    #[test]
    fn entidades_externas_sao_recusadas() {
        let svg = r#"<?xml version="1.0"?>
<!DOCTYPE svg [ <!ENTITY xxe SYSTEM "file:///etc/passwd"> ]>
<svg xmlns="http://www.w3.org/2000/svg"><text>&xxe;</text></svg>"#;
        assert_eq!(prepare(svg.as_bytes()).unwrap_err(), Refusal::Entities);
        let svg = r#"<!DOCTYPE svg [ <!ENTITY % p SYSTEM "http://evil.example/x.dtd"> %p; ]>
<svg xmlns="http://www.w3.org/2000/svg"><text>&ext;</text></svg>"#;
        assert_eq!(prepare(svg.as_bytes()).unwrap_err(), Refusal::Entities);
    }

    #[test]
    fn billion_laughs_e_recusado_rapido() {
        let mut dtd = String::from(r#"<!DOCTYPE svg [ <!ENTITY lol0 "lol">"#);
        for i in 1..=12 {
            let prev = format!("&lol{};", i - 1).repeat(10);
            dtd.push_str(&format!(r#"<!ENTITY lol{i} "{prev}">"#));
        }
        dtd.push_str("]>");
        let svg = format!(r#"{dtd}<svg xmlns="http://www.w3.org/2000/svg"><text>&lol12;</text></svg>"#);
        let start = std::time::Instant::now();
        assert_eq!(prepare(svg.as_bytes()).unwrap_err(), Refusal::Entities);
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn entidade_interna_simples_funciona() {
        // Estilo do Illustrator: namespaces em entidades.
        let svg = r#"<?xml version="1.0"?>
<!DOCTYPE svg PUBLIC "-//W3C//DTD SVG 1.1//EN" "http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd" [
  <!ENTITY ns_svg "http://www.w3.org/2000/svg">
  <!-- comentário com ] e > -->
  <!ATTLIST svg xmlns:xlink CDATA "http://evil.example">
]>
<svg xmlns="&ns_svg;"><rect width="1" height="1"/></svg>"#;
        let out = clean(svg);
        assert!(out.contains(r#"xmlns="http://www.w3.org/2000/svg""#), "{out}");
        assert!(!out.contains("DOCTYPE") && !out.contains("evil"), "{out}");
    }

    #[test]
    fn muitas_expansoes_de_entidade_sao_recusadas() {
        let value = "x".repeat(1000);
        let refs = "&big;".repeat(10_000); // 10 MB depois de expandir
        let svg = format!(r#"<!DOCTYPE svg [<!ENTITY big "{value}">]><svg xmlns="http://www.w3.org/2000/svg"><text>{refs}</text></svg>"#);
        assert_eq!(prepare(svg.as_bytes()).unwrap_err(), Refusal::Entities);
    }

    #[test]
    fn use_recursivo_e_recusado() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg"><g id="a"><use href="#a"/></g></svg>"##;
        assert_eq!(prepare(svg.as_bytes()).unwrap_err(), Refusal::TooComplex);
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg"><defs><g id="a"><use href="#b"/></g><g id="b"><use href="#a"/></g></defs><use href="#a"/></svg>"##;
        assert_eq!(prepare(svg.as_bytes()).unwrap_err(), Refusal::TooComplex);
        // Ciclo por url(#...) também.
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg"><pattern id="p"><rect fill="url(#p)" width="1" height="1"/></pattern></svg>"##;
        assert_eq!(prepare(svg.as_bytes()).unwrap_err(), Refusal::TooComplex);
    }

    #[test]
    fn use_exponencial_e_recusado_rapido() {
        // 10 níveis de 10 <use>: 10^10 cópias se desenhado.
        let mut svg = String::from(r#"<svg xmlns="http://www.w3.org/2000/svg"><defs><rect id="l0" width="1" height="1"/>"#);
        for i in 1..=10 {
            svg.push_str(&format!(r#"<g id="l{i}">"#));
            for _ in 0..10 {
                svg.push_str(&format!(r##"<use href="#l{}"/>"##, i - 1));
            }
            svg.push_str("</g>");
        }
        svg.push_str(r##"</defs><use href="#l10"/></svg>"##);
        let start = std::time::Instant::now();
        assert_eq!(prepare(svg.as_bytes()).unwrap_err(), Refusal::TooComplex);
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn reuso_normal_de_gradiente_passa() {
        let mut svg = String::from(r#"<svg xmlns="http://www.w3.org/2000/svg"><defs><linearGradient id="g"><stop offset="0"/><stop offset="1"/></linearGradient></defs>"#);
        for _ in 0..2000 {
            svg.push_str(r##"<rect fill="url(#g)" width="1" height="1"/>"##);
        }
        svg.push_str("</svg>");
        assert!(prepare(svg.as_bytes()).is_ok());
    }

    #[test]
    fn aninhamento_profundo_nao_estoura_a_pilha() {
        let depth = 20_000;
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg">{}{}</svg>"#,
            "<g>".repeat(depth),
            "</g>".repeat(depth)
        );
        // Aceito ou recusado, mas sem travar nem cair.
        let _ = prepare(svg.as_bytes());
    }

    #[test]
    fn svg_invalido_e_recusado() {
        for bad in [
            "",
            "isto não é xml",
            r#"<svg xmlns="http://www.w3.org/2000/svg"><rect></svg>"#,
            r#"<html><body/></html>"#,
            "<svg\u{0}/>",
        ] {
            assert!(prepare(bad.as_bytes()).is_err(), "{bad:?}");
        }
        assert_eq!(prepare(&[0xff, 0xfe, 0x3c, 0x00]).unwrap_err(), Refusal::Invalid);
    }

    #[test]
    fn arquivo_grande_demais_e_recusado() {
        let big = vec![b' '; MAX_SOURCE_BYTES + 1];
        assert_eq!(prepare(&big).unwrap_err(), Refusal::TooBig);
    }

    #[test]
    fn svgz_e_aceito_e_bomba_gzip_e_recusada() {
        use flate2::{write::GzEncoder, Compression};
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(SIMPLE.as_bytes()).unwrap();
        let gz = enc.finish().unwrap();
        assert_eq!(prepare(&gz).unwrap().xml, SIMPLE);
        assert!(is_gzip(&gz));
        let (text, more) = source_text(&gz, 20);
        assert_eq!(text, SIMPLE.as_bytes()[..20]);
        assert!(more);

        let mut enc = GzEncoder::new(Vec::new(), Compression::best());
        enc.write_all(&vec![b' '; MAX_XML_BYTES + 10]).unwrap();
        let bomb = enc.finish().unwrap();
        assert!(bomb.len() < 100_000);
        assert_eq!(prepare(&bomb).unwrap_err(), Refusal::TooBig);
    }

    #[test]
    fn tipo_svg() {
        assert!(is_svg("image/svg+xml", "x"));
        assert!(is_svg("image/svg+xml-compressed", "x"));
        assert!(is_svg("", "Logo.SVG"));
        assert!(is_svg("application/octet-stream", "a.svgz"));
        assert!(!is_svg("image/png", "a.png"));
    }

    #[test]
    fn caixa_mantem_proporcao_e_amplia() {
        assert_eq!(fit_box(16, 16, 256, 256), (256, 256));
        assert_eq!(fit_box(200, 100, 256, 256), (256, 128));
        assert_eq!(fit_box(1, 100_000, 256, 256), (1, 256));
        assert_eq!(fit_box(100_000, 1, 256, 256), (256, 1));
    }

    #[test]
    fn saida_do_filho_e_conferida() {
        let mut data = MAGIC.to_vec();
        for n in [10u32, 20, 2, 3, 1] {
            data.extend_from_slice(&n.to_le_bytes());
        }
        data.extend_from_slice(&[7u8; 2 * 3 * 4]);
        let o = parse_output(&data, 256, 256).unwrap();
        assert_eq!((o.intrinsic, o.width, o.height, o.removed), ((10, 20), 2, 3, 1));
        // Faltando ou sobrando bytes, maior que o pedido, cabeçalho errado.
        assert!(parse_output(&data[..data.len() - 1], 256, 256).is_none());
        assert!(parse_output(&[data.clone(), vec![0]].concat(), 256, 256).is_none());
        assert!(parse_output(&data, 1, 256).is_none());
        let mut bad = data.clone();
        bad[0] = b'X';
        assert!(parse_output(&bad, 256, 256).is_none());
        assert!(parse_output(b"CSVG", 256, 256).is_none());
    }
}
