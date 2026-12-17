//! Janela "Comprimir": nome do arquivo, formato e quanto comprimir.
//!
//! Abre sempre em ZIP com a compressão normal e um nome livre já
//! preenchido: apertar Enter cria o .zip de costume. O nome é conferido
//! enquanto se digita, e o botão só funciona com um nome que dê para usar.

use std::cell::{Cell, RefCell};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gtk::pango;
use gtk::prelude::*;

use crate::archive::{Format, Level, MAX_NAME, WRITABLE};

/// O que o usuário escolheu.
#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    /// Nome sem a extensão do formato.
    pub stem: String,
    pub format: Format,
    pub level: Level,
}

// ----------------------------------------------------------------------
// Nome (sem interface; testado no fim do arquivo)
// ----------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum NameProblem {
    Empty,
    Slash,
    TooLong,
    /// Já existe um item com este nome (com a extensão).
    Exists(String),
}

/// Confere o nome digitado e devolve o nome sem a extensão. Quem digitar a
/// extensão do formato escolhido ("fotos.zip") não a ganha repetida.
fn check_name(dir: &Path, text: &str, format: Format) -> Result<String, NameProblem> {
    let ext = format.extension();
    let text = text.trim();
    let stem = match text.len().checked_sub(ext.len()) {
        Some(cut) if text.is_char_boundary(cut) && text[cut..].eq_ignore_ascii_case(ext) => text[..cut].trim_end(),
        _ => text,
    };
    if stem.is_empty() {
        return Err(NameProblem::Empty);
    }
    if stem.contains('/') {
        return Err(NameProblem::Slash);
    }
    let name = format!("{stem}{ext}");
    if name.len() > MAX_NAME {
        return Err(NameProblem::TooLong);
    }
    // Sem seguir atalhos: um atalho quebrado também ocupa o nome.
    if fs::symlink_metadata(dir.join(&name)).is_ok() {
        return Err(NameProblem::Exists(name));
    }
    Ok(stem.to_string())
}

/// Primeiro nome livre: "fotos", "fotos 2", "fotos 3"... Um nome longo
/// demais é encurtado.
fn suggest(dir: &Path, name: &str, format: Format) -> String {
    let mut cut = name.len().min(MAX_NAME - format.extension().len() - " 9999".len());
    while !name.is_char_boundary(cut) {
        cut -= 1;
    }
    let base = name[..cut].trim_end();
    let taken = |stem: &str| fs::symlink_metadata(dir.join(format!("{stem}{}", format.extension()))).is_ok();
    if !taken(base) {
        return base.to_string();
    }
    (2..=9999).map(|n| format!("{base} {n}")).find(|s| !taken(s)).unwrap_or_else(|| base.to_string())
}

/// Nome para as mensagens: um muito longo perde o meio, e não o fim, que
/// tem a extensão. O nome inteiro continua no campo.
fn shorten(name: &str) -> String {
    const ENDS: usize = 20;
    let chars: Vec<char> = name.chars().collect();
    if chars.len() <= 2 * ENDS + 1 {
        return name.to_string();
    }
    let start: String = chars[..ENDS].iter().collect();
    let end: String = chars[chars.len() - ENDS..].iter().collect();
    format!("{start}…{end}")
}

fn description(format: Format) -> &'static str {
    match format {
        Format::Zip => tr!("Abre em qualquer sistema: Windows, macOS e Linux."),
        Format::TarGz => tr!("Rápido e muito usado no Linux."),
        Format::TarBz2 => tr!("Costuma ficar menor que o .tar.gz, mas demora mais."),
        Format::TarXz => tr!("Costuma ser o menor de todos, mas é o mais demorado."),
        _ => tr!("Só junta os itens num arquivo, sem comprimir."),
    }
}

// ----------------------------------------------------------------------
// Janela
// ----------------------------------------------------------------------

struct Dialog {
    dir: PathBuf,
    /// Nome de partida, para sugerir outro ao trocar de formato.
    name: String,
    entry: gtk::Entry,
    /// Sob o nome: o arquivo que será criado ou o problema do nome. A linha
    /// existe sempre, para o resto não pular quando o aviso aparece.
    status: gtk::Label,
    format: gtk::ComboBoxText,
    level: gtk::ComboBoxText,
    level_label: gtk::Label,
    description: gtk::Label,
    button: gtk::Widget,
    /// O usuário mexeu no nome: ele não é mais trocado pela sugestão.
    edited: Cell<bool>,
    updating: Cell<bool>,
}

/// Mostra a janela. `name` é o nome sugerido, sem a extensão do formato;
/// `on_accept` só é chamado se o usuário confirmar.
pub fn show(parent: Option<&gtk::Window>, dir: &Path, name: &str, on_accept: impl FnOnce(Choice) + 'static) {
    let (dialog, this) = build(parent, dir, name);
    let on_accept = RefCell::new(Some(on_accept));
    dialog.connect_response(move |d, response| {
        if response != gtk::ResponseType::Accept {
            d.close();
            return;
        }
        // Confere de novo: o nome pode ter sido ocupado com a janela aberta.
        let Some(choice) = this.refresh() else { return };
        let accept = on_accept.borrow_mut().take();
        d.close();
        if let Some(accept) = accept {
            accept(choice);
        }
    });
}

fn build(parent: Option<&gtk::Window>, dir: &Path, name: &str) -> (gtk::Dialog, Rc<Dialog>) {
    let dialog = gtk::Dialog::with_buttons(
        Some(tr!("Comprimir")),
        parent,
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        &[(tr!("Cancelar"), gtk::ResponseType::Cancel), (tr!("Comprimir"), gtk::ResponseType::Accept)],
    );
    dialog.set_default_response(gtk::ResponseType::Accept);
    // A altura acompanha o conteúdo: sem vão sobrando nem botões espremidos.
    dialog.set_resizable(false);
    let button = dialog.widget_for_response(gtk::ResponseType::Accept).expect("botão Comprimir");
    button.style_context().add_class("suggested-action");

    // Três grupos (nome, formato, compressão): o texto de apoio fica junto
    // do campo dele, e o espaço maior separa um grupo do outro.
    const GROUP_GAP: i32 = 16;
    let grid = gtk::Grid::new();
    grid.set_column_spacing(12);
    grid.set_row_spacing(4);
    grid.set_margin_bottom(18);
    grid.set_width_request(460);
    // As margens são da área toda: os botões alinham com os campos.
    let content = dialog.content_area();
    content.set_margin_start(18);
    content.set_margin_end(18);
    content.set_margin_top(18);
    content.set_margin_bottom(12);
    content.pack_start(&grid, true, true, 0);
    let field = |text: &str, row: i32, widget: &gtk::Widget| {
        let l = gtk::Label::new(Some(text));
        l.set_xalign(1.0);
        l.set_mnemonic_widget(Some(widget));
        if row > 0 {
            l.set_margin_top(GROUP_GAP);
            widget.set_margin_top(GROUP_GAP);
        }
        widget.set_hexpand(true);
        grid.attach(&l, 0, row, 1, 1);
        grid.attach(widget, 1, row, 1, 1);
        l
    };
    let note = |row: i32| {
        let l = gtk::Label::new(None);
        l.set_xalign(0.0);
        l.set_line_wrap(true);
        l.set_line_wrap_mode(pango::WrapMode::WordChar);
        // Quem manda na largura são os campos; o texto quebra dentro dela.
        l.set_max_width_chars(30);
        l.style_context().add_class("dim-label");
        grid.attach(&l, 1, row, 1, 1);
        l
    };

    let entry = gtk::Entry::new();
    entry.set_activates_default(true);
    field(tr!("Nome:"), 0, entry.upcast_ref());
    let status = note(1);

    let format = gtk::ComboBoxText::new();
    for f in WRITABLE {
        format.append(Some(f.extension()), f.extension());
    }
    format.set_active_id(Some(Format::Zip.extension()));
    field(tr!("Formato:"), 2, format.upcast_ref());
    let description = note(3);

    let level = gtk::ComboBoxText::new();
    level.append(Some("rapida"), tr!("Rápida (arquivo maior)"));
    level.append(Some("normal"), tr!("Normal"));
    level.append(Some("maxima"), tr!("Máxima (mais demorada)"));
    level.set_active_id(Some("normal"));
    let level_label = field(tr!("Compressão:"), 4, level.upcast_ref());

    let this = Rc::new(Dialog {
        dir: dir.to_path_buf(),
        name: name.to_string(),
        entry: entry.clone(),
        status,
        format: format.clone(),
        level,
        level_label,
        description,
        button,
        edited: Cell::new(false),
        updating: Cell::new(false),
    });

    let t = this.clone();
    entry.connect_changed(move |_| {
        if !t.updating.get() {
            t.edited.set(true);
            t.refresh();
        }
    });
    let t = this.clone();
    format.connect_changed(move |_| t.format_changed());

    dialog.show_all();
    this.format_changed();
    entry.grab_focus();
    (dialog, this)
}

impl Dialog {
    fn format(&self) -> Format {
        let id = self.format.active_id();
        WRITABLE.into_iter().find(|f| id.as_deref() == Some(f.extension())).unwrap_or(Format::Zip)
    }

    fn level(&self) -> Level {
        match self.level.active_id().as_deref() {
            Some("rapida") => Level::Fast,
            Some("maxima") => Level::Best,
            _ => Level::Normal,
        }
    }

    fn format_changed(&self) {
        let format = self.format();
        self.description.set_text(description(format));
        self.level.set_sensitive(format.has_level());
        self.level_label.set_sensitive(format.has_level());
        // Um nome livre em .zip pode estar ocupado em .tar.gz, e vice-versa.
        if !self.edited.get() {
            self.updating.set(true);
            self.entry.set_text(&suggest(&self.dir, &self.name, format));
            self.updating.set(false);
        }
        self.refresh();
    }

    /// Confere o nome, mostra o problema (se houver) e devolve a escolha.
    fn refresh(&self) -> Option<Choice> {
        let format = self.format();
        let result = check_name(&self.dir, &self.entry.text(), format);
        let message = match &result {
            Ok(stem) => tr!("Será criado “{}”.", shorten(&format!("{stem}{}", format.extension()))),
            // Vazio: basta o botão desligado (o espaço guarda o lugar da linha).
            Err(NameProblem::Empty) => " ".to_string(),
            Err(NameProblem::Slash) => tr!("O nome não pode conter “/”.").to_string(),
            Err(NameProblem::TooLong) => tr!("O nome é longo demais.").to_string(),
            Err(NameProblem::Exists(name)) => tr!("Já existe um item chamado “{}” nesta pasta.", shorten(name)),
        };
        self.status.set_text(&message);
        let is_problem = !matches!(result, Ok(_) | Err(NameProblem::Empty));
        let style = self.status.style_context();
        let (add, remove) = if is_problem { ("error", "dim-label") } else { ("dim-label", "error") };
        style.remove_class(remove);
        style.add_class(add);
        self.button.set_sensitive(result.is_ok());
        result.ok().map(|stem| Choice { stem, format, level: self.level() })
    }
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
    fn confere_o_nome_digitado() {
        let dir = temp_dir("comprimir-nome");
        fs::write(dir.join("fotos.zip"), "x").unwrap();
        std::os::unix::fs::symlink("nao-existe", dir.join("quebrado.zip")).unwrap();
        let ok = |s: &str| Ok(s.to_string());
        assert_eq!(check_name(&dir, "  viagem ", Format::Zip), ok("viagem"));
        // A extensão do formato não se repete; outra faz parte do nome.
        assert_eq!(check_name(&dir, "viagem.ZIP", Format::Zip), ok("viagem"));
        assert_eq!(check_name(&dir, "viagem.tar.gz", Format::TarGz), ok("viagem"));
        assert_eq!(check_name(&dir, "viagem.zip", Format::TarGz), ok("viagem.zip"));
        assert_eq!(check_name(&dir, "ação", Format::Zip), ok("ação"));
        assert_eq!(check_name(&dir, "日本", Format::Zip), ok("日本"));
        for empty in ["", "   ", ".zip", " .zip "] {
            assert_eq!(check_name(&dir, empty, Format::Zip), Err(NameProblem::Empty), "{empty:?}");
        }
        assert_eq!(check_name(&dir, "a/b", Format::Zip), Err(NameProblem::Slash));
        assert_eq!(check_name(&dir, "../b", Format::Zip), Err(NameProblem::Slash));
        assert_eq!(check_name(&dir, &"ç".repeat(130), Format::Zip), Err(NameProblem::TooLong));
        let exists = |n: &str| Err(NameProblem::Exists(n.to_string()));
        assert_eq!(check_name(&dir, "fotos", Format::Zip), exists("fotos.zip"));
        assert_eq!(check_name(&dir, "fotos.zip", Format::Zip), exists("fotos.zip"));
        assert_eq!(check_name(&dir, "quebrado", Format::Zip), exists("quebrado.zip"));
        // Em outro formato, o nome está livre.
        assert_eq!(check_name(&dir, "fotos", Format::TarXz), ok("fotos"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sugere_um_nome_livre_em_cada_formato() {
        let dir = temp_dir("comprimir-sugestao");
        fs::write(dir.join("nota.txt.zip"), "x").unwrap();
        fs::write(dir.join("nota.txt 2.zip"), "x").unwrap();
        assert_eq!(suggest(&dir, "nota.txt", Format::Zip), "nota.txt 3");
        assert_eq!(suggest(&dir, "nota.txt", Format::TarGz), "nota.txt");
        // Um nome no limite do Linux (255 bytes) vira uma sugestão que serve.
        for format in WRITABLE {
            let s = suggest(&dir, &"ç".repeat(127), format);
            assert_eq!(check_name(&dir, &s, format), Ok(s.clone()));
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn encurta_so_nomes_longos() {
        assert_eq!(shorten("relatório.tar.gz"), "relatório.tar.gz");
        assert_eq!(shorten(&"ç".repeat(41)), "ç".repeat(41));
        let s = shorten(&format!("{}.tar.gz", "ção".repeat(40)));
        assert_eq!(s.chars().count(), 41);
        assert!(s.contains('…') && s.ends_with(".tar.gz"));
    }

    /// Mexe nos campos da janela de verdade, sem simular teclado nem mouse.
    /// Precisa de display: cargo test janela_de_comprimir -- --ignored
    #[test]
    #[ignore]
    fn janela_de_comprimir() {
        gtk::init().expect("este teste precisa de display (DISPLAY)");
        let dir = temp_dir("comprimir-janela");
        fs::write(dir.join("fotos.zip"), "x").unwrap();

        let (dialog, d) = build(None, &dir, "fotos");
        let pump = || {
            while gtk::events_pending() {
                gtk::main_iteration();
            }
        };
        let problem = |d: &Dialog| d.status.style_context().has_class("error");
        let choice = |stem: &str, format, level| Some(Choice { stem: stem.into(), format, level });
        // Como abre: ZIP, normal, nome livre, pronto para o Enter.
        assert_eq!(d.refresh(), choice("fotos 2", Format::Zip, Level::Normal));
        assert!(d.button.is_sensitive() && !problem(&d) && d.level.is_sensitive());
        // Trocar de formato refaz a sugestão; o .tar não tem nível.
        d.format.set_active_id(Some(".tar"));
        assert_eq!(d.entry.text(), "fotos");
        assert!(d.status.text().contains("fotos.tar"));
        assert!(!d.level.is_sensitive() && !d.level_label.is_sensitive());
        d.format.set_active_id(Some(".tar.xz"));
        d.level.set_active_id(Some("maxima"));
        assert_eq!(d.refresh(), choice("fotos", Format::TarXz, Level::Best));
        // Um nome digitado fica ao trocar de formato, e é conferido de novo.
        d.entry.set_text("outro");
        d.entry.set_text("fotos");
        d.format.set_active_id(Some(".zip"));
        assert_eq!(d.entry.text(), "fotos");
        assert!(problem(&d) && !d.button.is_sensitive());
        assert_eq!(d.refresh(), None);
        d.entry.set_text("");
        assert!(!problem(&d) && !d.button.is_sensitive());
        d.entry.set_text("outro");
        assert!(d.button.is_sensitive());
        dialog.close();
        pump(); // o fechamento só acontece na volta seguinte do laço

        // Cancelar não chama ninguém; confirmar chama uma vez.
        let got = Rc::new(RefCell::new(Vec::new()));
        for response in [gtk::ResponseType::Cancel, gtk::ResponseType::DeleteEvent, gtk::ResponseType::Accept] {
            let g = got.clone();
            show(None, &dir, "fotos", move |c| g.borrow_mut().push(c));
            let top = gtk::Window::list_toplevels()
                .into_iter()
                .filter_map(|w| w.downcast::<gtk::Dialog>().ok())
                .find(|w| w.is_visible())
                .expect("janela aberta");
            top.response(response);
            pump();
        }
        assert_eq!(*got.borrow(), vec![choice("fotos 2", Format::Zip, Level::Normal).unwrap()]);
        let _ = fs::remove_dir_all(&dir);
    }
}
