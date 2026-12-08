//! Preferências lembradas entre sessões, em ~/.config/colunas/colunas.ini:
//! tamanho da janela, largura da barra lateral, visualização escolhida,
//! largura das colunas e arquivos ocultos.

use std::path::PathBuf;

use gtk::glib;

#[derive(Clone, Debug)]
pub struct Settings {
    pub width: i32,
    pub height: i32,
    pub maximized: bool,
    pub sidebar_width: i32,
    pub view_mode: String,
    pub show_hidden: bool,
    pub column_width: i32,
    pub show_preview: bool,
    pub show_sidebar: bool,
    pub show_pathbar: bool,
    pub show_statusbar: bool,
    pub folder_sizes: bool,
    pub show_shelf: bool,
    /// Tocar músicas ao selecionar (no painel de pré-visualização).
    pub autoplay: bool,
    /// Mostrar ícones ao lado das opções do menu de contexto.
    pub menu_icons: bool,
    /// Terminal embutido: "baixo" ou "direita", e o tamanho em cada lado.
    pub terminal_side: String,
    pub terminal_height: i32,
    pub terminal_width: i32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            width: 1000,
            height: 640,
            maximized: false,
            sidebar_width: 200,
            view_mode: "columns".to_string(),
            show_hidden: false,
            column_width: 230,
            show_preview: true,
            show_sidebar: true,
            show_pathbar: true,
            show_statusbar: true,
            folder_sizes: true,
            show_shelf: false,
            autoplay: false,
            menu_icons: true,
            terminal_side: "baixo".to_string(),
            terminal_height: 220,
            terminal_width: 480,
        }
    }
}

fn path() -> PathBuf {
    glib::user_config_dir().join("colunas").join("colunas.ini")
}

pub fn load() -> Settings {
    let mut s = Settings::default();
    let file = glib::KeyFile::new();
    if file.load_from_file(path(), glib::KeyFileFlags::NONE).is_err() {
        return s;
    }
    let int = |group: &str, key: &str, default: i32| file.integer(group, key).unwrap_or(default);
    s.width = int("janela", "largura", s.width).clamp(500, 10000);
    s.height = int("janela", "altura", s.height).clamp(350, 10000);
    s.maximized = file.boolean("janela", "maximizada").unwrap_or(false);
    s.sidebar_width = int("janela", "barra-lateral", s.sidebar_width).clamp(120, 600);
    if let Ok(mode) = file.string("visualizacao", "modo") {
        if ["icons", "list", "columns", "gallery"].contains(&mode.as_str()) {
            s.view_mode = mode.to_string();
        }
    }
    s.show_hidden = file.boolean("visualizacao", "mostrar-ocultos").unwrap_or(false);
    s.column_width = int("visualizacao", "largura-colunas", s.column_width).clamp(120, 800);
    let flag = |key: &str| file.boolean("exibir", key).unwrap_or(true);
    s.show_preview = flag("pre-visualizacao");
    s.show_sidebar = flag("barra-lateral");
    s.show_pathbar = flag("barra-de-caminho");
    s.show_statusbar = flag("barra-de-status");
    s.folder_sizes = flag("tamanho-das-pastas");
    s.show_shelf = file.boolean("exibir", "prateleira").unwrap_or(false);
    s.autoplay = file.boolean("exibir", "tocar-ao-selecionar").unwrap_or(false);
    s.menu_icons = file.boolean("exibir", "icones-no-menu").unwrap_or(true);
    if let Ok(side) = file.string("terminal", "lado") {
        if ["baixo", "direita"].contains(&side.as_str()) {
            s.terminal_side = side.to_string();
        }
    }
    s.terminal_height = int("terminal", "altura", s.terminal_height).clamp(80, 4000);
    s.terminal_width = int("terminal", "largura", s.terminal_width).clamp(80, 4000);
    s
}

/// Abre o arquivo existente (para não apagar chaves gravadas por outra parte
/// do programa).
fn open_existing() -> glib::KeyFile {
    let file = glib::KeyFile::new();
    let _ = file.load_from_file(path(), glib::KeyFileFlags::KEEP_COMMENTS);
    file
}

fn write(file: &glib::KeyFile) {
    let p = path();
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = file.save_to_file(&p);
}

/// Seções da barra lateral que o usuário recolheu.
pub fn load_collapsed_sections() -> Vec<String> {
    open_existing()
        .string("barra-lateral", "recolhidas")
        .map(|v| v.split('\n').filter(|s| !s.is_empty()).map(str::to_string).collect())
        .unwrap_or_default()
}

pub fn save_collapsed_sections(sections: &[String]) {
    let file = open_existing();
    file.set_string("barra-lateral", "recolhidas", &sections.join("\n"));
    write(&file);
}

pub fn save(s: &Settings) {
    let file = open_existing();
    file.set_comment(None, None, " Preferências do Colunas (pode apagar este arquivo para voltar ao padrão)").ok();
    file.set_integer("janela", "largura", s.width);
    file.set_integer("janela", "altura", s.height);
    file.set_boolean("janela", "maximizada", s.maximized);
    file.set_integer("janela", "barra-lateral", s.sidebar_width);
    file.set_string("visualizacao", "modo", &s.view_mode);
    file.set_boolean("visualizacao", "mostrar-ocultos", s.show_hidden);
    file.set_integer("visualizacao", "largura-colunas", s.column_width);
    file.set_boolean("exibir", "pre-visualizacao", s.show_preview);
    file.set_boolean("exibir", "barra-lateral", s.show_sidebar);
    file.set_boolean("exibir", "barra-de-caminho", s.show_pathbar);
    file.set_boolean("exibir", "barra-de-status", s.show_statusbar);
    file.set_boolean("exibir", "tamanho-das-pastas", s.folder_sizes);
    file.set_boolean("exibir", "prateleira", s.show_shelf);
    file.set_boolean("exibir", "tocar-ao-selecionar", s.autoplay);
    file.set_boolean("exibir", "icones-no-menu", s.menu_icons);
    file.set_string("terminal", "lado", &s.terminal_side);
    file.set_integer("terminal", "altura", s.terminal_height);
    file.set_integer("terminal", "largura", s.terminal_width);
    write(&file);
}

/// Limite de velocidade das operações de arquivo (bytes por segundo; 0 = sem limite).
pub fn load_speed_limit() -> u64 {
    open_existing()
        .uint64("operacoes", "limite-velocidade")
        .unwrap_or(0)
}

pub fn save_speed_limit(limit: u64) {
    let file = open_existing();
    file.set_uint64("operacoes", "limite-velocidade", limit);
    write(&file);
}

// ----------------------------------------------------------------------
// Volume do player de música
// ----------------------------------------------------------------------

/// Volume da primeira vez (posição da barra, 0..1): baixo, para não assustar.
pub const DEFAULT_MUSIC_VOLUME: f64 = 0.3;

/// Volume (posição da barra, 0..1) e mudo, como estão no arquivo.
/// Valor ausente, inválido ou fora da faixa nunca vira volume alto.
fn music_volume_from(file: &glib::KeyFile) -> (f64, bool) {
    let volume = match file.double("musica", "volume") {
        Ok(v) if v.is_finite() => v.clamp(0.0, 1.0),
        _ => DEFAULT_MUSIC_VOLUME,
    };
    let muted = file.boolean("musica", "mudo").unwrap_or(false);
    (volume, muted)
}

pub fn load_music_volume() -> (f64, bool) {
    music_volume_from(&open_existing())
}

pub fn save_music_volume(volume: f64, muted: bool) {
    let file = open_existing();
    file.set_double("musica", "volume", volume.clamp(0.0, 1.0));
    file.set_boolean("musica", "mudo", muted);
    write(&file);
}

/// O usuário já abriu o controle de volume (o aviso da primeira vez some).
pub fn load_music_volume_hint_seen() -> bool {
    open_existing().boolean("musica", "aviso-volume-visto").unwrap_or(false)
}

pub fn save_music_volume_hint_seen() {
    let file = open_existing();
    file.set_boolean("musica", "aviso-volume-visto", true);
    write(&file);
}

// ----------------------------------------------------------------------
// Visualização lembrada por pasta (~/.config/colunas/pastas.ini)
// ----------------------------------------------------------------------

fn folders_path() -> PathBuf {
    glib::user_config_dir().join("colunas").join("pastas.ini")
}

/// A chave é um resumo (MD5) do endereço da pasta: endereços podem ter
/// caracteres que o formato .ini não aceita.
fn folder_key(uri: &str) -> String {
    glib::compute_checksum_for_data(glib::ChecksumType::Md5, uri.as_bytes())
        .map(|s| s.to_string())
        .unwrap_or_default()
}

/// Visualização que o usuário escolheu para esta pasta ("icons", "list"...).
pub fn folder_view(uri: &str) -> Option<String> {
    let file = glib::KeyFile::new();
    file.load_from_file(folders_path(), glib::KeyFileFlags::NONE).ok()?;
    file.string("pastas", &folder_key(uri)).ok().map(|s| s.to_string())
}

pub fn set_folder_view(uri: &str, mode: &str) {
    let file = glib::KeyFile::new();
    let _ = file.load_from_file(folders_path(), glib::KeyFileFlags::NONE);
    file.set_string("pastas", &folder_key(uri), mode);
    let p = folders_path();
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = file.save_to_file(&p);
}

// ----------------------------------------------------------------------
// Sessão: janelas e abas abertas (~/.config/colunas/sessao.ini)
// ----------------------------------------------------------------------

/// Uma janela salva: abas (endereço, visualização) e a aba ativa.
pub struct SavedWindow {
    pub tabs: Vec<(String, String)>,
    pub active: usize,
}

fn session_path() -> PathBuf {
    glib::user_config_dir().join("colunas").join("sessao.ini")
}

pub fn save_session(windows: &[SavedWindow]) {
    let file = glib::KeyFile::new();
    file.set_comment(None, None, " Janelas e abas abertas quando o Colunas foi fechado").ok();
    for (i, w) in windows.iter().enumerate() {
        let group = format!("janela{i}");
        let uris: Vec<&str> = w.tabs.iter().map(|(u, _)| u.as_str()).collect();
        let modes: Vec<&str> = w.tabs.iter().map(|(_, m)| m.as_str()).collect();
        file.set_string(&group, "abas", &uris.join("\n"));
        file.set_string(&group, "modos", &modes.join("\n"));
        file.set_integer(&group, "ativa", w.active as i32);
    }
    let p = session_path();
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = file.save_to_file(&p);
}

pub fn load_session() -> Vec<SavedWindow> {
    let file = glib::KeyFile::new();
    if file.load_from_file(session_path(), glib::KeyFileFlags::NONE).is_err() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for group in file.groups().iter() {
        let group = group.as_str();
        let Ok(uris) = file.string(group, "abas") else { continue };
        let modes = file.string(group, "modos").map(|s| s.to_string()).unwrap_or_default();
        let mut modes = modes.split('\n');
        let tabs: Vec<(String, String)> = uris
            .split('\n')
            .filter(|u| !u.is_empty())
            .map(|u| (u.to_string(), modes.next().unwrap_or("columns").to_string()))
            .collect();
        if tabs.is_empty() {
            continue;
        }
        let active = (file.integer(group, "ativa").unwrap_or(0).max(0) as usize).min(tabs.len() - 1);
        out.push(SavedWindow { tabs, active });
    }
    out
}

// ----------------------------------------------------------------------
// Servidores usados em "Conectar a Servidor"
// ----------------------------------------------------------------------

pub fn load_recent_servers() -> Vec<String> {
    open_existing()
        .string("servidores", "recentes")
        .map(|v| v.split('\n').filter(|s| !s.is_empty()).map(str::to_string).collect())
        .unwrap_or_default()
}

pub fn add_recent_server(uri: &str) {
    let mut list = load_recent_servers();
    list.retain(|u| u != uri);
    list.insert(0, uri.to_string());
    list.truncate(10);
    let file = open_existing();
    file.set_string("servidores", "recentes", &list.join("\n"));
    write(&file);
}

// ----------------------------------------------------------------------
// Idioma da interface
// ----------------------------------------------------------------------

/// Código do idioma escolhido ("pt-BR", "en"), se o usuário já escolheu um.
pub fn load_language() -> Option<String> {
    open_existing().string("interface", "idioma").ok().map(|s| s.to_string())
}

pub fn save_language(code: &str) {
    let file = open_existing();
    file.set_string("interface", "idioma", code);
    write(&file);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keyfile(text: &str) -> glib::KeyFile {
        let file = glib::KeyFile::new();
        file.load_from_data(text, glib::KeyFileFlags::NONE).unwrap();
        file
    }

    #[test]
    fn volume_da_musica_comeca_baixo() {
        assert_eq!(music_volume_from(&keyfile("")), (DEFAULT_MUSIC_VOLUME, false));
        assert!(DEFAULT_MUSIC_VOLUME <= 0.3);
    }

    #[test]
    fn volume_da_musica_lembrado() {
        assert_eq!(music_volume_from(&keyfile("[musica]\nvolume=0.75\nmudo=true\n")), (0.75, true));
    }

    #[test]
    fn volume_da_musica_invalido_nao_fica_alto() {
        // Fora da faixa: limitado; lixo ou NaN: volta ao padrão baixo.
        assert_eq!(music_volume_from(&keyfile("[musica]\nvolume=8\n")).0, 1.0);
        assert_eq!(music_volume_from(&keyfile("[musica]\nvolume=-2\n")).0, 0.0);
        assert_eq!(music_volume_from(&keyfile("[musica]\nvolume=alto\n")).0, DEFAULT_MUSIC_VOLUME);
        assert_eq!(music_volume_from(&keyfile("[musica]\nvolume=nan\n")).0, DEFAULT_MUSIC_VOLUME);
        assert_eq!(music_volume_from(&keyfile("[musica]\nvolume=inf\n")).0, DEFAULT_MUSIC_VOLUME);
        assert!(!music_volume_from(&keyfile("[musica]\nmudo=talvez\n")).1);
    }
}
