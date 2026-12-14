//! Informações do computador (no estilo do neofetch) mostradas no painel
//! lateral de `computer:///`, no lugar da seção "Informações" (ver
//! `preview::build_computer`).
//!
//! Segurança e estabilidade:
//! - nenhum programa é executado: só se leem caminhos fixos de /proc, /sys
//!   e /etc (ou /usr/lib), cada leitura com tamanho máximo;
//! - a coleta roda fora da linha da interface (`gio::spawn_blocking`);
//! - os textos vindos do sistema são limpos (sem caracteres de controle,
//!   com tamanho máximo) e mostrados como texto puro, nunca como markup;
//! - cada campo falha sozinho: o que não der para ler some da lista.
//!
//! Sem IP, MAC, números de série nem usuário@máquina (o texto copiado
//! costuma ir parar em fóruns).

use std::io::{BufRead, Read};
use std::path::Path;
use std::sync::OnceLock;

use gtk::prelude::*;
use gtk::{gdk, gio};

use crate::util;

/// Leitura máxima de um arquivo pequeno do sistema.
const MAX_READ: u64 = 64 * 1024;
/// Leitura máxima do pci.ids (o arquivo tem cerca de 1,5 MB).
const MAX_PCI_IDS: u64 = 8 * 1024 * 1024;
/// Tamanho máximo de um valor mostrado.
const MAX_VALUE_CHARS: usize = 120;
/// Quantos dispositivos PCI olhar, no máximo.
const MAX_PCI_DEVICES: usize = 512;

/// Lugares do banco de nomes de PCI: Arch/Manjaro/CachyOS e Fedora usam
/// hwdata; Debian/Ubuntu/Mint/Zorin, misc; openSUSE, /usr/share.
const PCI_IDS_PATHS: [&str; 4] = [
    "/usr/share/hwdata/pci.ids",
    "/usr/share/misc/pci.ids",
    "/usr/share/pci.ids",
    "/usr/local/share/pci.ids",
];

/// Textos que os fabricantes deixam no lugar do modelo.
const DMI_PLACEHOLDERS: [&str; 16] = [
    "to be filled by o.e.m.",
    "to be filled by oem",
    "default string",
    "system product name",
    "system manufacturer",
    "system version",
    "not applicable",
    "not specified",
    "none",
    "o.e.m.",
    "oem",
    "unknown",
    "type1productconfigid",
    "x.x",
    "invalid",
    "123456789",
];

/// Campos, na ordem em que aparecem.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Os,
    Host,
    Kernel,
    Uptime,
    Desktop,
    Theme,
    Icons,
    Resolution,
    Shell,
    Cpu,
    Gpu,
    Memory,
    Swap,
    Disk,
}

impl Field {
    fn label(self) -> &'static str {
        match self {
            Field::Os => tr!("Sistema"),
            Field::Host => tr!("Computador"),
            Field::Kernel => tr!("Kernel"),
            Field::Uptime => tr!("Tempo ligado"),
            Field::Desktop => tr!("Ambiente"),
            Field::Theme => tr!("Tema"),
            Field::Icons => tr!("Ícones"),
            Field::Resolution => tr!("Resolução"),
            Field::Shell => tr!("Shell"),
            Field::Cpu => tr!("Processador"),
            Field::Gpu => tr!("Placa de vídeo"),
            Field::Memory => tr!("Memória"),
            Field::Swap => tr!("Swap"),
            Field::Disk => tr!("Disco (/)"),
        }
    }
}

/// O que a coleta em segundo plano encontrou.
#[derive(Default, Debug)]
struct Collected {
    rows: Vec<(Field, String)>,
}

// ----------------------------------------------------------------------
// Leitura segura
// ----------------------------------------------------------------------

/// Lê no máximo `MAX_READ` bytes de um arquivo de texto do sistema.
fn read_small(path: &Path) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(MAX_READ).read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// Primeira linha de um arquivo do sistema, limpa (vazia = nada).
fn read_value(path: &str) -> Option<String> {
    let text = read_small(Path::new(path))?;
    let v = clean(text.lines().next().unwrap_or(""));
    (!v.is_empty()).then_some(v)
}

/// Tira caracteres de controle, junta espaços e corta textos longos.
fn clean(s: &str) -> String {
    let joined = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if joined.chars().count() > MAX_VALUE_CHARS {
        let cut: String = joined.chars().take(MAX_VALUE_CHARS - 1).collect();
        format!("{}…", cut.trim_end())
    } else {
        joined
    }
}

// ----------------------------------------------------------------------
// Sistema operacional
// ----------------------------------------------------------------------

/// Lê um valor do os-release, tirando aspas e escapes.
pub(crate) fn os_release_value(text: &str, key: &str) -> Option<String> {
    for line in text.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix(key).and_then(|r| r.strip_prefix('=')) else {
            continue;
        };
        let raw = rest.trim();
        let value = if let Some(inner) = raw.strip_prefix('"').and_then(|r| r.strip_suffix('"')) {
            let mut out = String::new();
            let mut chars = inner.chars();
            while let Some(c) = chars.next() {
                if c == '\\' {
                    if let Some(n) = chars.next() {
                        out.push(n);
                    }
                } else {
                    out.push(c);
                }
            }
            out
        } else if let Some(inner) = raw.strip_prefix('\'').and_then(|r| r.strip_suffix('\'')) {
            inner.to_string()
        } else {
            raw.to_string()
        };
        let value = clean(&value);
        return (!value.is_empty()).then_some(value);
    }
    None
}

/// Texto do os-release: /etc primeiro, /usr/lib como alternativa
/// (openSUSE e outras guardam o original lá).
pub(crate) fn os_release_text() -> Option<String> {
    read_small(Path::new("/etc/os-release"))
        .or_else(|| read_small(Path::new("/usr/lib/os-release")))
}

/// "Linux Mint 22.3 (x86_64)".
fn os_name(text: &str) -> Option<String> {
    let name = os_release_value(text, "PRETTY_NAME").or_else(|| {
        let name = os_release_value(text, "NAME")?;
        Some(match os_release_value(text, "VERSION") {
            Some(v) => format!("{name} {v}"),
            None => name,
        })
    })?;
    Some(format!("{name} ({})", std::env::consts::ARCH))
}

// ----------------------------------------------------------------------
// Computador
// ----------------------------------------------------------------------

fn is_placeholder(s: &str) -> bool {
    let lower = s.trim().to_lowercase();
    lower.is_empty() || DMI_PLACEHOLDERS.contains(&lower.as_str())
}

/// Junta fabricante, modelo e (só na Lenovo, que põe o nome comercial
/// ali) a versão, sem textos de enchimento nem o fabricante repetido.
fn host_name(vendor: Option<&str>, product: Option<&str>, version: Option<&str>) -> Option<String> {
    let vendor = vendor.filter(|v| !is_placeholder(v));
    let product = product.filter(|p| !is_placeholder(p))?;
    let mut parts: Vec<&str> = Vec::new();
    if let Some(v) = vendor {
        if !product.to_lowercase().starts_with(&v.to_lowercase()) {
            parts.push(v);
        }
    }
    parts.push(product);
    if let Some(ver) = version.filter(|v| !is_placeholder(v)) {
        if vendor.is_some_and(|v| v.eq_ignore_ascii_case("lenovo")) && ver != product {
            parts.push(ver);
        }
    }
    Some(clean(&parts.join(" ")))
}

fn host() -> Option<String> {
    let dmi = |f: &str| read_value(&format!("/sys/devices/virtual/dmi/id/{f}"));
    let (vendor, product, version) = (dmi("sys_vendor"), dmi("product_name"), dmi("product_version"));
    host_name(vendor.as_deref(), product.as_deref(), version.as_deref())
        .or_else(|| {
            // PCs montados: o modelo da placa-mãe.
            let (vendor, board) = (dmi("board_vendor"), dmi("board_name"));
            host_name(vendor.as_deref(), board.as_deref(), None)
        })
        // ARM (Raspberry Pi e afins): a árvore de dispositivos.
        .or_else(|| read_value("/proc/device-tree/model"))
}

// ----------------------------------------------------------------------
// Tempo ligado
// ----------------------------------------------------------------------

fn parse_uptime(text: &str) -> Option<u64> {
    let secs: f64 = text.split_whitespace().next()?.parse().ok()?;
    (secs.is_finite() && secs >= 0.0).then_some(secs as u64)
}

fn format_uptime(secs: u64) -> String {
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3600;
    let mins = (secs % 3600) / 60;
    let hm = if hours > 0 { format!("{hours} h {mins} min") } else { format!("{mins} min") };
    if days > 0 {
        format!("{}, {hm}", trn!("{} dia", "{} dias", days))
    } else {
        hm
    }
}

// ----------------------------------------------------------------------
// Ambiente e shell
// ----------------------------------------------------------------------

/// "ubuntu:GNOME" → "GNOME"; "X-Cinnamon" → "Cinnamon". `distro_id` é o
/// ID= do os-release (Ubuntu e Zorin põem o próprio nome na lista).
fn desktop_name(current: Option<&str>, session: Option<&str>, distro_id: Option<&str>) -> Option<String> {
    let mut names: Vec<String> = Vec::new();
    if let Some(cur) = current {
        for part in cur.split(':') {
            let part = part.trim();
            let part = part.strip_prefix("X-").unwrap_or(part);
            if part.is_empty() || distro_id.is_some_and(|id| id.eq_ignore_ascii_case(part)) {
                continue;
            }
            if !names.iter().any(|n| n.eq_ignore_ascii_case(part)) {
                names.push(part.to_string());
            }
        }
    }
    let mut out = names.join(", ");
    if out.is_empty() {
        out = clean(std::env::var("DESKTOP_SESSION").ok()?.as_str());
        if out.is_empty() {
            return None;
        }
    }
    match session.map(|s| s.trim().to_lowercase()).as_deref() {
        Some("wayland") => out.push_str(" (Wayland)"),
        Some("x11") => out.push_str(" (X11)"),
        _ => {}
    }
    Some(clean(&out))
}

fn shell_name(shell: &str) -> Option<String> {
    let name = clean(Path::new(shell).file_name()?.to_str()?);
    (!name.is_empty()).then_some(name)
}

// ----------------------------------------------------------------------
// Processador
// ----------------------------------------------------------------------

/// Nome do processador no /proc/cpuinfo (x86, ARM, POWER, MIPS).
fn cpu_model(cpuinfo: &str) -> Option<String> {
    for key in ["model name", "Hardware", "Processor", "cpu model", "cpu"] {
        for line in cpuinfo.lines() {
            let Some((k, v)) = line.split_once(':') else { continue };
            if k.trim() == key {
                let v = v.trim();
                // Em ARM antigos, "Processor" às vezes é só um número.
                if !v.is_empty() && !v.chars().all(|c| c.is_ascii_digit()) {
                    return Some(v.to_string());
                }
            }
        }
    }
    None
}

/// Tira (R), (TM), "CPU", "Processor" e a frequência do nome.
fn tidy_cpu(name: &str) -> String {
    let mut s = name.to_string();
    if let Some(i) = s.find(" @ ") {
        s.truncate(i);
    }
    for junk in ["(R)", "(r)", "(TM)", "(tm)"] {
        s = s.replace(junk, "");
    }
    let words: Vec<&str> = s
        .split_whitespace()
        .filter(|w| *w != "CPU" && *w != "Processor" && !w.ends_with("-Core"))
        .collect();
    clean(&words.join(" "))
}

/// "0-7,9,11-12" → 11.
fn count_cpu_list(list: &str) -> Option<usize> {
    let mut total = 0usize;
    for part in list.trim().split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        match part.split_once('-') {
            Some((a, b)) => {
                let (a, b): (usize, usize) = (a.parse().ok()?, b.parse().ok()?);
                total = total.checked_add(b.checked_sub(a)?.checked_add(1)?)?;
            }
            None => {
                part.parse::<usize>().ok()?;
                total = total.checked_add(1)?;
            }
        }
    }
    (total > 0).then_some(total)
}

/// Processador sem formatação (guardado em cache; a frequência é
/// formatada na hora, porque o separador decimal muda com o idioma).
#[derive(Debug, Clone)]
struct CpuInfo {
    name: String,
    count: Option<usize>,
    max_khz: Option<u64>,
}

fn cpu_info() -> Option<CpuInfo> {
    let info = read_small(Path::new("/proc/cpuinfo")).unwrap_or_default();
    let name = tidy_cpu(&cpu_model(&info)?);
    if name.is_empty() {
        return None;
    }
    let count = read_small(Path::new("/sys/devices/system/cpu/online"))
        .and_then(|l| count_cpu_list(&l))
        .or_else(|| {
            let n = info.lines().filter(|l| l.starts_with("processor")).count();
            (n > 0).then_some(n)
        });
    // kHz; não existe em máquinas virtuais.
    let max_khz = read_value("/sys/devices/system/cpu/cpu0/cpufreq/cpuinfo_max_freq")
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|k| *k > 0);
    Some(CpuInfo { name, count, max_khz })
}

/// "Intel Core i5-10400F (12) @ 4,30 GHz".
fn format_cpu(cpu: &CpuInfo) -> String {
    let mut out = cpu.name.clone();
    if let Some(n) = cpu.count {
        out.push_str(&format!(" ({n})"));
    }
    if let Some(khz) = cpu.max_khz {
        out.push_str(&format!(" @ {} GHz", crate::i18n::format_decimal(khz as f64 / 1e6, 2)));
    }
    out
}

// ----------------------------------------------------------------------
// Placa de vídeo
// ----------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct PciGpu {
    vendor: u16,
    device: u16,
    driver: Option<String>,
}

fn parse_hex16(s: &str) -> Option<u16> {
    u16::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok()
}

/// Placas de vídeo no barramento PCI (classe 0x03: VGA, 3D, outras).
/// Funciona com driver livre ou proprietário, e sem driver também.
fn pci_gpus() -> Vec<PciGpu> {
    let Ok(dir) = std::fs::read_dir("/sys/bus/pci/devices") else { return Vec::new() };
    let mut found: Vec<(String, PciGpu)> = Vec::new();
    for entry in dir.flatten().take(MAX_PCI_DEVICES) {
        let path = entry.path();
        let class = read_small(&path.join("class")).unwrap_or_default();
        if !class.trim().starts_with("0x03") {
            continue;
        }
        let (Some(vendor), Some(device)) = (
            read_small(&path.join("vendor")).and_then(|v| parse_hex16(&v)),
            read_small(&path.join("device")).and_then(|v| parse_hex16(&v)),
        ) else {
            continue;
        };
        let driver = std::fs::read_link(path.join("driver"))
            .ok()
            .and_then(|p| p.file_name().map(|n| clean(&n.to_string_lossy())))
            .filter(|d| !d.is_empty());
        let addr = entry.file_name().to_string_lossy().to_string();
        found.push((addr, PciGpu { vendor, device, driver }));
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found.into_iter().map(|(_, g)| g).collect()
}

/// Procura no pci.ids os nomes (fabricante, modelo) de cada par de IDs,
/// numa só passada.
fn pci_names<R: BufRead>(mut reader: R, ids: &[(u16, u16)]) -> Vec<(Option<String>, Option<String>)> {
    let mut out = vec![(None, None); ids.len()];
    let mut current_vendor: Option<u16> = None;
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let text = String::from_utf8_lossy(&line);
        let text = text.trim_end_matches(['\n', '\r']);
        if text.is_empty() || text.starts_with('#') {
            continue;
        }
        // Começo da lista de classes: acabaram os fabricantes.
        if text.starts_with("C ") {
            break;
        }
        if let Some(rest) = text.strip_prefix('\t') {
            if rest.starts_with('\t') {
                continue; // subsistema
            }
            let Some(vendor) = current_vendor else { continue };
            let Some((id, name)) = rest.split_once("  ") else { continue };
            let Some(device) = parse_hex16(id) else { continue };
            for (i, want) in ids.iter().enumerate() {
                if *want == (vendor, device) {
                    out[i].1 = Some(clean(name));
                }
            }
        } else {
            let Some((id, name)) = text.split_once("  ") else {
                current_vendor = None;
                continue;
            };
            current_vendor = parse_hex16(id);
            if let Some(vendor) = current_vendor {
                for (i, want) in ids.iter().enumerate() {
                    if want.0 == vendor {
                        out[i].0 = Some(clean(name));
                    }
                }
            }
        }
    }
    out
}

/// "Advanced Micro Devices, Inc. [AMD/ATI]" → "AMD";
/// "NVIDIA Corporation" → "NVIDIA".
fn short_vendor(name: &str) -> String {
    if let (Some(a), Some(b)) = (name.find('['), name.rfind(']')) {
        if a < b {
            let inner = &name[a + 1..b];
            let first = inner.split('/').next().unwrap_or(inner).trim();
            if !first.is_empty() {
                return first.to_string();
            }
        }
    }
    let mut s = name.trim().to_string();
    for suffix in [", Inc.", " Inc.", " Corporation", " Corp.", " Co., Ltd.", " Ltd.", " GmbH"] {
        if let Some(t) = s.strip_suffix(suffix) {
            s = t.trim().to_string();
        }
    }
    s
}

/// "Navi 23 [Radeon RX 6600/6600 XT/6600M]" → "Radeon RX 6600/6600 XT/6600M".
fn short_device(name: &str) -> String {
    if let (Some(a), Some(b)) = (name.rfind('['), name.rfind(']')) {
        if a < b {
            let inner = name[a + 1..b].trim();
            if !inner.is_empty() {
                return inner.to_string();
            }
        }
    }
    name.trim().to_string()
}

fn gpu_label(gpu: &PciGpu, vendor_name: Option<&str>, device_name: Option<&str>) -> String {
    let base = match (vendor_name, device_name) {
        (Some(v), Some(d)) => {
            let v = short_vendor(v);
            let d = short_device(d);
            if d.to_lowercase().starts_with(&v.to_lowercase()) {
                d
            } else {
                format!("{v} {d}")
            }
        }
        (Some(v), None) => format!("{} {:04x}", short_vendor(v), gpu.device),
        _ => format!("PCI {:04x}:{:04x}", gpu.vendor, gpu.device),
    };
    match &gpu.driver {
        Some(d) => clean(&format!("{base} ({d})")),
        None => clean(&base),
    }
}

fn gpus() -> Vec<String> {
    let gpus = pci_gpus();
    if gpus.is_empty() {
        return Vec::new();
    }
    let ids: Vec<(u16, u16)> = gpus.iter().map(|g| (g.vendor, g.device)).collect();
    let names = PCI_IDS_PATHS
        .iter()
        .find_map(|p| std::fs::File::open(p).ok())
        .map(|f| pci_names(std::io::BufReader::new(f.take(MAX_PCI_IDS)), &ids))
        .unwrap_or_else(|| vec![(None, None); ids.len()]);
    gpus.iter()
        .zip(names)
        .map(|(g, (v, d))| gpu_label(g, v.as_deref(), d.as_deref()))
        .collect()
}

// ----------------------------------------------------------------------
// Memória e disco
// ----------------------------------------------------------------------

/// Valor em kB de uma linha do /proc/meminfo, em bytes.
fn meminfo_bytes(text: &str, key: &str) -> Option<u64> {
    text.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        if k.trim() != key {
            return None;
        }
        v.split_whitespace().next()?.parse::<u64>().ok()?.checked_mul(1024)
    })
}

/// (usado, total), em bytes.
type Usage = (u64, u64);

/// (memória usada, total) e (swap usado, total).
fn memory(text: &str) -> (Option<Usage>, Option<Usage>) {
    let mem = meminfo_bytes(text, "MemTotal").filter(|t| *t > 0).and_then(|total| {
        // Kernels antigos não têm MemAvailable.
        let avail = meminfo_bytes(text, "MemAvailable").or_else(|| {
            Some(
                meminfo_bytes(text, "MemFree")?
                    .saturating_add(meminfo_bytes(text, "Buffers").unwrap_or(0))
                    .saturating_add(meminfo_bytes(text, "Cached").unwrap_or(0)),
            )
        })?;
        Some((total.saturating_sub(avail), total))
    });
    let swap = meminfo_bytes(text, "SwapTotal").filter(|t| *t > 0).and_then(|total| {
        let free = meminfo_bytes(text, "SwapFree")?;
        Some((total.saturating_sub(free), total))
    });
    (mem, swap)
}

/// "7,2 GB / 16,7 GB (43%)".
fn format_usage(used: u64, total: u64) -> String {
    let pct = if total > 0 { (used as f64 * 100.0 / total as f64).round() as u64 } else { 0 };
    format!("{} / {} ({pct}%)", util::format_size(used), util::format_size(total))
}

/// Uso da partição raiz (local por definição; não toca montagens de rede).
fn disk() -> Option<String> {
    let info = gio::File::for_path("/")
        .query_filesystem_info(
            "filesystem::size,filesystem::used,filesystem::free,filesystem::type",
            gio::Cancellable::NONE,
        )
        .ok()?;
    let size = info.attribute_uint64("filesystem::size");
    if size == 0 {
        return None;
    }
    // btrfs (openSUSE, CachyOS) informa "used" à parte; se não houver,
    // calcula pelo livre.
    let used = if info.has_attribute("filesystem::used") {
        info.attribute_uint64("filesystem::used")
    } else {
        size.saturating_sub(info.attribute_uint64("filesystem::free"))
    };
    let mut out = format_usage(used, size);
    if let Some(kind) = info.attribute_string("filesystem::type") {
        let kind = clean(&kind);
        if !kind.is_empty() {
            out.push_str(&format!(" – {kind}"));
        }
    }
    Some(out)
}

// ----------------------------------------------------------------------
// Coleta
// ----------------------------------------------------------------------

/// O que não muda com o computador ligado: lido uma vez só (na visão em
/// Colunas, cada troca de seleção em computer:/// refaz o painel, e o
/// pci.ids tem 1,5 MB).
#[derive(Debug)]
struct Fixed {
    os: Option<String>,
    distro_id: Option<String>,
    host: Option<String>,
    kernel: Option<String>,
    cpu: Option<CpuInfo>,
    gpus: Vec<String>,
}

fn fixed() -> &'static Fixed {
    static FIXED: OnceLock<Fixed> = OnceLock::new();
    FIXED.get_or_init(|| {
        let os = os_release_text().unwrap_or_default();
        Fixed {
            os: os_name(&os),
            distro_id: os_release_value(&os, "ID"),
            host: host(),
            kernel: read_value("/proc/sys/kernel/osrelease"),
            cpu: cpu_info(),
            gpus: gpus(),
        }
    })
}

/// Tudo o que não depende do GTK (roda fora da linha da interface).
fn collect() -> Collected {
    let mut c = Collected::default();
    let fixed = fixed();
    if let Some(name) = &fixed.os {
        c.rows.push((Field::Os, name.clone()));
    }
    if let Some(h) = &fixed.host {
        c.rows.push((Field::Host, h.clone()));
    }
    if let Some(k) = &fixed.kernel {
        c.rows.push((Field::Kernel, k.clone()));
    }
    if let Some(secs) = read_small(Path::new("/proc/uptime")).and_then(|t| parse_uptime(&t)) {
        c.rows.push((Field::Uptime, format_uptime(secs)));
    }
    let desktop = desktop_name(
        std::env::var("XDG_CURRENT_DESKTOP").ok().as_deref(),
        std::env::var("XDG_SESSION_TYPE").ok().as_deref(),
        fixed.distro_id.as_deref(),
    );
    if let Some(d) = desktop {
        c.rows.push((Field::Desktop, d));
    }
    if let Some(s) = std::env::var("SHELL").ok().and_then(|s| shell_name(&s)) {
        c.rows.push((Field::Shell, s));
    }
    if let Some(p) = &fixed.cpu {
        c.rows.push((Field::Cpu, format_cpu(p)));
    }
    for g in &fixed.gpus {
        c.rows.push((Field::Gpu, g.clone()));
    }
    let meminfo = read_small(Path::new("/proc/meminfo")).unwrap_or_default();
    let (mem, swap) = memory(&meminfo);
    if let Some((used, total)) = mem {
        c.rows.push((Field::Memory, format_usage(used, total)));
    }
    if let Some((used, total)) = swap {
        c.rows.push((Field::Swap, format_usage(used, total)));
    }
    if let Some(d) = disk() {
        c.rows.push((Field::Disk, d));
    }
    c
}

/// Tema, ícones e resolução: vêm do GTK (só na linha da interface).
fn gtk_rows() -> Vec<(Field, String)> {
    let mut rows = Vec::new();
    if let Some(settings) = gtk::Settings::default() {
        if let Some(t) = settings.gtk_theme_name().map(|s| clean(&s)).filter(|s| !s.is_empty()) {
            rows.push((Field::Theme, t));
        }
        if let Some(t) = settings.gtk_icon_theme_name().map(|s| clean(&s)).filter(|s| !s.is_empty()) {
            rows.push((Field::Icons, t));
        }
    }
    if let Some(display) = gdk::Display::default() {
        let screens: Vec<String> = (0..display.n_monitors().clamp(0, 16))
            .filter_map(|i| display.monitor(i))
            .map(|m| {
                let g = m.geometry();
                let scale = m.scale_factor().max(1);
                let mut s = format!(
                    "{}x{}",
                    g.width().saturating_mul(scale),
                    g.height().saturating_mul(scale)
                );
                let hz = m.refresh_rate().saturating_add(500) / 1000; // mHz → Hz
                if hz > 0 {
                    s.push_str(&format!(" @ {hz} Hz"));
                }
                s
            })
            .collect();
        if !screens.is_empty() {
            rows.push((Field::Resolution, screens.join(", ")));
        }
    }
    rows
}

/// Linhas prontas ("Processador", "Intel Core i5…"), na ordem dos campos.
/// A leitura do sistema começa já, fora da linha da interface (não espera
/// o `.await`); tema, ícones e resolução vêm do GTK, na hora do `.await`,
/// que deve ser na linha da interface.
pub fn rows() -> impl std::future::Future<Output = Vec<(String, String)>> {
    let handle = gio::spawn_blocking(collect);
    async move {
        let mut rows = handle.await.map(|c| c.rows).unwrap_or_default();
        rows.extend(gtk_rows());
        ordered(rows).into_iter().map(|(f, v)| (f.label().to_string(), v)).collect()
    }
}

/// Junta as linhas na ordem dos campos (a placa de vídeo pode repetir).
fn ordered(mut rows: Vec<(Field, String)>) -> Vec<(Field, String)> {
    rows.sort_by_key(|(f, _)| *f as u8);
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_release_com_aspas_e_escapes() {
        let t = "NAME=\"Linux Mint\"\nPRETTY_NAME=\"Linux Mint 22.3\"\nID=linuxmint\nLOGO=distributor-logo-linuxmint\n";
        assert_eq!(os_release_value(t, "PRETTY_NAME").as_deref(), Some("Linux Mint 22.3"));
        assert_eq!(os_release_value(t, "ID").as_deref(), Some("linuxmint"));
        assert_eq!(os_release_value(t, "NAME").as_deref(), Some("Linux Mint"));
        let t = "PRETTY_NAME=\"A \\\"B\\\" \\$C\"\nVERSION='15.6'\n";
        assert_eq!(os_release_value(t, "PRETTY_NAME").as_deref(), Some("A \"B\" $C"));
        assert_eq!(os_release_value(t, "VERSION").as_deref(), Some("15.6"));
        assert_eq!(os_release_value(t, "ID"), None);
        // Chave parecida não conta.
        assert_eq!(os_release_value("PRETTY_NAMEX=a", "PRETTY_NAME"), None);
    }

    #[test]
    fn nome_do_sistema_sem_pretty_name() {
        let n = os_name("NAME=CachyOS\n").unwrap();
        assert!(n.starts_with("CachyOS ("));
        let n = os_name("NAME=\"openSUSE Leap\"\nVERSION=\"15.6\"\n").unwrap();
        assert!(n.starts_with("openSUSE Leap 15.6 ("));
        assert_eq!(os_name(""), None);
    }

    #[test]
    fn limpa_controles_e_corta() {
        assert_eq!(clean("a\u{1b}[31mb\n c\t"), "a [31mb c");
        let long = "x".repeat(500);
        let c = clean(&long);
        assert_eq!(c.chars().count(), MAX_VALUE_CHARS);
        assert!(c.ends_with('…'));
    }

    #[test]
    fn computador_sem_enchimento() {
        assert_eq!(
            host_name(Some("Gigabyte Technology Co., Ltd."), Some("H510M S2H V2"), Some("Default string")).as_deref(),
            Some("Gigabyte Technology Co., Ltd. H510M S2H V2")
        );
        assert_eq!(host_name(Some("System manufacturer"), Some("To Be Filled By O.E.M."), None), None);
        assert_eq!(
            host_name(Some("LENOVO"), Some("20L5CTO1WW"), Some("ThinkPad T480")).as_deref(),
            Some("LENOVO 20L5CTO1WW ThinkPad T480")
        );
        // Versão só na Lenovo.
        assert_eq!(host_name(Some("Dell Inc."), Some("XPS 13 9310"), Some("1.0")).as_deref(), Some("Dell Inc. XPS 13 9310"));
        // Fabricante já no nome do modelo.
        assert_eq!(host_name(Some("QEMU"), Some("QEMU Standard PC"), None).as_deref(), Some("QEMU Standard PC"));
    }

    #[test]
    fn tempo_ligado() {
        assert_eq!(parse_uptime("12345.67 9876.5\n"), Some(12345));
        assert_eq!(parse_uptime("lixo"), None);
        assert_eq!(parse_uptime("-5 1"), None);
        assert_eq!(format_uptime(59), "0 min");
        assert_eq!(format_uptime(3 * 3600 + 7 * 60), "3 h 7 min");
    }

    #[test]
    fn ambiente_de_trabalho() {
        assert_eq!(desktop_name(Some("X-Cinnamon"), Some("x11"), Some("linuxmint")).as_deref(), Some("Cinnamon (X11)"));
        assert_eq!(desktop_name(Some("ubuntu:GNOME"), Some("wayland"), Some("ubuntu")).as_deref(), Some("GNOME (Wayland)"));
        assert_eq!(desktop_name(Some("zorin:GNOME"), Some("x11"), Some("zorin")).as_deref(), Some("GNOME (X11)"));
        assert_eq!(desktop_name(Some("KDE"), Some("wayland"), Some("opensuse-tumbleweed")).as_deref(), Some("KDE (Wayland)"));
        assert_eq!(desktop_name(Some("MATE"), Some("tty"), None).as_deref(), Some("MATE"));
    }

    #[test]
    fn nome_do_shell() {
        assert_eq!(shell_name("/usr/bin/fish").as_deref(), Some("fish"));
        assert_eq!(shell_name("/bin/bash").as_deref(), Some("bash"));
        assert_eq!(shell_name(""), None);
    }

    #[test]
    fn processador_x86_e_arm() {
        let x86 = "processor\t: 0\nmodel name\t: Intel(R) Core(TM) i5-10400 CPU @ 2.90GHz\n";
        assert_eq!(tidy_cpu(&cpu_model(x86).unwrap()), "Intel Core i5-10400");
        let amd = "model name\t: AMD Ryzen 7 5800X 8-Core Processor\n";
        assert_eq!(tidy_cpu(&cpu_model(amd).unwrap()), "AMD Ryzen 7 5800X");
        let arm = "processor\t: 0\nBogoMIPS\t: 108.00\nHardware\t: BCM2835\n";
        assert_eq!(cpu_model(arm).as_deref(), Some("BCM2835"));
        let arm_num = "Processor\t: 0\n";
        assert_eq!(cpu_model(arm_num), None);
        let ppc = "cpu\t\t: POWER9 (raw), altivec supported\n";
        assert_eq!(cpu_model(ppc).as_deref(), Some("POWER9 (raw), altivec supported"));
    }

    #[test]
    fn conta_processadores() {
        assert_eq!(count_cpu_list("0-11\n"), Some(12));
        assert_eq!(count_cpu_list("0-7,9,11-12"), Some(11));
        assert_eq!(count_cpu_list("0"), Some(1));
        assert_eq!(count_cpu_list("5-2"), None);
        assert_eq!(count_cpu_list("x"), None);
        assert_eq!(count_cpu_list(""), None);
        // Valores absurdos não estouram a conta (sem pânico).
        assert_eq!(count_cpu_list(&format!("0-{}", usize::MAX)), None);
        assert_eq!(count_cpu_list(&format!("0-{},5", usize::MAX - 1)), None);
    }

    #[test]
    fn formato_do_processador() {
        let mut c = CpuInfo { name: "AMD Ryzen 5 5600G".into(), count: Some(12), max_khz: None };
        assert_eq!(format_cpu(&c), "AMD Ryzen 5 5600G (12)");
        c.max_khz = Some(4_400_000);
        let t = format_cpu(&c);
        assert!(t.starts_with("AMD Ryzen 5 5600G (12) @ 4"), "{t}");
        assert!(t.ends_with("40 GHz"), "{t}");
        c.count = None;
        c.max_khz = None;
        assert_eq!(format_cpu(&c), "AMD Ryzen 5 5600G");
    }

    #[test]
    fn memoria_sem_estouro() {
        let big = u64::MAX / 1024;
        let t = format!("MemTotal: {big} kB\nMemFree: {big} kB\nBuffers: {big} kB\nCached: {big} kB\n");
        let (mem, _) = memory(&t);
        assert!(mem.is_some());
    }

    const PCI_IDS: &str = "# comentário\n\
1002  Advanced Micro Devices, Inc. [AMD/ATI]\n\
\t699f  Navi 23 [Radeon RX 6600/6600 XT/6600M]\n\
\t\t1458 2329  subsistema\n\
10de  NVIDIA Corporation\n\
\t2504  GA106 [GeForce RTX 3060 Lite Hash Rate]\n\
8086  Intel Corporation\n\
\t4c8a  RocketLake-S GT1 [UHD Graphics 750]\n\
80ee  InnoTek Systemberatung GmbH\n\
\tbeef  VirtualBox Graphics Adapter\n\
C 03  Display controller\n\
\t00  VGA compatible controller\n";

    #[test]
    fn nomes_no_pci_ids() {
        let ids = [(0x1002, 0x699f), (0x10de, 0x2504), (0x8086, 0x4c8a), (0x80ee, 0xbeef), (0x1234, 0x1111), (0x1002, 0x0000)];
        let names = pci_names(PCI_IDS.as_bytes(), &ids);
        let label = |i: usize, driver: Option<&str>| {
            let g = PciGpu { vendor: ids[i].0, device: ids[i].1, driver: driver.map(String::from) };
            gpu_label(&g, names[i].0.as_deref(), names[i].1.as_deref())
        };
        assert_eq!(label(0, Some("amdgpu")), "AMD Radeon RX 6600/6600 XT/6600M (amdgpu)");
        assert_eq!(label(1, Some("nvidia")), "NVIDIA GeForce RTX 3060 Lite Hash Rate (nvidia)");
        assert_eq!(label(2, Some("i915")), "Intel UHD Graphics 750 (i915)");
        assert_eq!(label(3, Some("vboxvideo")), "InnoTek Systemberatung VirtualBox Graphics Adapter (vboxvideo)");
        // Sem nome no banco: os IDs e o driver.
        assert_eq!(label(4, Some("nouveau")), "PCI 1234:1111 (nouveau)");
        assert_eq!(label(5, None), "AMD 0000");
    }

    #[test]
    fn memoria_e_swap() {
        let t = "MemTotal:       16000000 kB\nMemFree:  1000 kB\nMemAvailable:    6000000 kB\nSwapTotal:  2000000 kB\nSwapFree:   1500000 kB\n";
        let (mem, swap) = memory(t);
        assert_eq!(mem, Some((10_000_000 * 1024, 16_000_000 * 1024)));
        assert_eq!(swap, Some((500_000 * 1024, 2_000_000 * 1024)));
        // Sem MemAvailable (kernel antigo) e sem swap.
        let t = "MemTotal: 1000 kB\nMemFree: 200 kB\nBuffers: 100 kB\nCached: 300 kB\nSwapTotal: 0 kB\nSwapFree: 0 kB\n";
        let (mem, swap) = memory(t);
        assert_eq!(mem, Some((400 * 1024, 1000 * 1024)));
        assert_eq!(swap, None);
        assert_eq!(memory(""), (None, None));
    }

    /// Mostra o que esta máquina informa (para conferir em cada distro):
    /// cargo test coleta_real -- --ignored --nocapture
    #[test]
    #[ignore]
    fn coleta_real() {
        let c = collect();
        for (f, v) in &c.rows {
            println!("{f:?}: {v}");
        }
        assert!(c.rows.iter().any(|(f, _)| *f == Field::Os));
    }

    #[test]
    fn ordem_dos_campos() {
        let rows = vec![
            (Field::Disk, "d".to_string()),
            (Field::Theme, "t".to_string()),
            (Field::Os, "o".to_string()),
            (Field::Gpu, "g1".to_string()),
            (Field::Gpu, "g2".to_string()),
        ];
        let f: Vec<_> = ordered(rows).into_iter().map(|(f, v)| (f, v)).collect();
        assert_eq!(f[0].0, Field::Os);
        assert_eq!(f[1].0, Field::Theme);
        assert_eq!((f[2].1.as_str(), f[3].1.as_str()), ("g1", "g2"));
        assert_eq!(f[4].0, Field::Disk);
    }
}
