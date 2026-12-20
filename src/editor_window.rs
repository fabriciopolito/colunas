//! Janela de edição de texto, aberta pelo botão "Editar arquivo" do
//! preview. As regras (o que pode ser editado) e o salvamento seguro
//! ficam em editor.rs; aqui fica só a interface.
//!
//! É um `gtk::Window` comum (não `ApplicationWindow`): os atalhos da
//! janela principal (`win.*`, como Ctrl+Z = desfazer operação de arquivo
//! ou Ctrl+D = duplicar) não valem aqui, e as teclas vão para o texto.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use sourceview4::prelude::*;

use crate::editor::{self, LineEnding, Opened, SaveError, SaveMode};

thread_local! {
    /// Janelas abertas, por arquivo (o mesmo arquivo não abre duas vezes).
    static WINDOWS: RefCell<HashMap<PathBuf, glib::WeakRef<gtk::Window>>> = RefCell::new(HashMap::new());
    /// Arquivos sendo conferidos (clique duplo no botão não abre duas janelas).
    static LOADING: RefCell<HashSet<PathBuf>> = RefCell::new(HashSet::new());
    /// Editores abertos (para saber se há algo por salvar antes de reiniciar).
    static EDITORS: RefCell<Vec<std::rc::Weak<Editor>>> = const { RefCell::new(Vec::new()) };
}

/// Nomes dos arquivos com alterações não salvas (ou salvando agora).
pub fn unsaved_names() -> Vec<String> {
    EDITORS.with(|e| {
        let mut list = e.borrow_mut();
        list.retain(|w| w.strong_count() > 0);
        list.iter()
            .filter_map(|w| w.upgrade())
            .filter(|ed| ed.saving.get() || ed.is_changed())
            .map(|ed| ed.name.clone())
            .collect()
    })
}

/// O que fazer depois de um salvamento que deu certo.
type AfterSave = Box<dyn FnOnce(&Rc<Editor>)>;

/// Pausa antes de comparar o texto com o original (digitação seguida
/// compara uma vez só).
const CHECK_DELAY_MS: u64 = 150;

/// Abre `path` para edição. Se já houver janela para ele, traz para a
/// frente. Se o arquivo não puder ser editado, chama `on_blocked` com o
/// motivo e não abre nada.
pub fn open(path: PathBuf, app: Option<gtk::Application>, on_blocked: impl FnOnce(String) + 'static) {
    if let Some(window) = WINDOWS.with(|w| w.borrow().get(&path).and_then(|w| w.upgrade())) {
        window.present();
        return;
    }
    if !LOADING.with(|l| l.borrow_mut().insert(path.clone())) {
        return;
    }
    glib::MainContext::default().spawn_local(async move {
        let p = path.clone();
        let result = gio::spawn_blocking(move || editor::open(&p)).await;
        LOADING.with(|l| l.borrow_mut().remove(&path));
        match result {
            Ok(Ok(opened)) => {
                let editor = Editor::new(opened, app.as_ref());
                EDITORS.with(|e| e.borrow_mut().push(Rc::downgrade(&editor)));
                let weak = editor.window.downgrade();
                WINDOWS.with(|w| w.borrow_mut().insert(path.clone(), weak));
                editor.window.connect_destroy(move |_| {
                    WINDOWS.with(|w| w.borrow_mut().remove(&path));
                });
                editor.window.present();
            }
            Ok(Err(blocked)) => on_blocked(blocked.message()),
            Err(_) => on_blocked(tr!("Erro inesperado ao abrir").to_string()),
        }
    });
}

struct Editor {
    window: gtk::Window,
    view: sourceview4::View,
    buffer: sourceview4::Buffer,
    /// O arquivo como está no disco (atualizado a cada salvamento).
    opened: RefCell<Opened>,
    saving: Cell<bool>,
    check_pending: Cell<bool>,
    /// Já decidido (salvo ou descartado): fechar sem perguntar.
    close_confirmed: Cell<bool>,
    /// Pediram para fechar durante um salvamento: fecha quando terminar.
    close_after_save: Cell<bool>,
    /// Pedido ao sistema para adiar o encerramento da sessão (0 = nenhum).
    inhibit_cookie: Cell<u32>,
    save_button: gtk::Button,
    keep_copy_button: gtk::Button,
    revert_button: gtk::Button,
    search_button: gtk::Button,
    search_bar: gtk::SearchBar,
    search_entry: gtk::SearchEntry,
    search_prev: gtk::Button,
    search_next: gtk::Button,
    search_label: gtk::Label,
    search_settings: sourceview4::SearchSettings,
    search_context: sourceview4::SearchContext,
    changed_bar: gtk::InfoBar,
    /// "Cópia do original guardada como …" (depois de salvar com cópia).
    notice_bar: gtk::InfoBar,
    notice_label: gtk::Label,
    error_bar: gtk::InfoBar,
    error_label: gtk::Label,
    reload_button: gtk::Widget,
    format_label: gtk::Label,
    position_label: gtk::Label,
    name: String,
    folder: String,
}

impl Editor {
    fn new(opened: Opened, app: Option<&gtk::Application>) -> Rc<Self> {
        let window = gtk::Window::new(gtk::WindowType::Toplevel);
        // Na aplicação: fechar a janela principal não fecha esta (e o
        // app continua aberto enquanto ela existir).
        window.set_application(app);
        window.set_default_size(900, 650);
        window.set_position(gtk::WindowPosition::Center);
        window.set_icon_name(Some("accessories-text-editor"));

        let name = opened.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let folder = opened.path.parent().map(|p| p.display().to_string()).unwrap_or_default();

        // Barra de ferramentas.
        let toolbar = gtk::Toolbar::new();
        toolbar.style_context().add_class("primary-toolbar");
        toolbar.set_icon_size(gtk::IconSize::SmallToolbar);
        let tool_button = |icon: &str, label: &str, tip: &str| {
            let button = gtk::Button::with_label(label);
            button.set_image(Some(&gtk::Image::from_icon_name(Some(icon), gtk::IconSize::SmallToolbar)));
            button.set_always_show_image(true);
            button.set_relief(gtk::ReliefStyle::None);
            button.set_focus_on_click(false);
            button.set_tooltip_text(Some(tip));
            let item = gtk::ToolItem::new();
            item.add(&button);
            toolbar.insert(&item, -1);
            button
        };
        let save_button = tool_button("document-save-symbolic", tr!("Salvar"), tr!("Salvar (Ctrl+S)"));
        let keep_copy_button = tool_button(
            "document-save-as-symbolic",
            tr!("Salvar e manter cópia"),
            &tr!("Salva e guarda o arquivo anterior como “{}”", backup_example(&opened.path)),
        );
        let revert_button = tool_button(
            "document-revert-symbolic",
            tr!("Cancelar alteração"),
            tr!("Volta ao conteúdo original (Ctrl+Z desfaz)"),
        );
        let search_button = tool_button("edit-find-symbolic", tr!("Buscar"), tr!("Buscar no arquivo (Ctrl+F)"));

        // Faixa "Alterado, aguardando salvamento".
        let changed_bar = gtk::InfoBar::new();
        changed_bar.set_message_type(gtk::MessageType::Warning);
        let changed_label = gtk::Label::new(Some(tr!("Alterado, aguardando salvamento")));
        changed_label.set_xalign(0.0);
        changed_bar.content_area().add(&changed_label);
        changed_bar.set_no_show_all(true);
        changed_label.show();

        // Faixa de aviso: onde ficou a cópia do original.
        let notice_bar = gtk::InfoBar::new();
        notice_bar.set_message_type(gtk::MessageType::Info);
        notice_bar.set_show_close_button(true);
        let notice_label = gtk::Label::new(None);
        notice_label.set_xalign(0.0);
        notice_label.set_line_wrap(true);
        notice_label.set_selectable(true);
        notice_bar.content_area().add(&notice_label);
        notice_label.show();
        notice_bar.set_no_show_all(true);
        notice_bar.connect_response(|bar, _| bar.hide());

        // Faixa de erro ao salvar.
        let error_bar = gtk::InfoBar::new();
        error_bar.set_message_type(gtk::MessageType::Error);
        error_bar.set_show_close_button(true);
        let error_label = gtk::Label::new(None);
        error_label.set_xalign(0.0);
        error_label.set_line_wrap(true);
        error_label.set_selectable(true);
        error_bar.content_area().add(&error_label);
        error_label.show();
        error_bar.add_button(tr!("Copiar meu texto"), gtk::ResponseType::Other(1));
        let reload_button: gtk::Widget = error_bar
            .add_button(tr!("Recarregar do disco"), gtk::ResponseType::Other(2))
            .expect("botão da faixa")
            .upcast();
        reload_button.set_tooltip_text(Some(tr!("Troca o texto pelo que está no disco (Ctrl+Z desfaz)")));
        error_bar.set_no_show_all(true);

        // Texto.
        let buffer = sourceview4::Buffer::new(None::<&gtk::TextTagTable>);
        let language = sourceview4::LanguageManager::default().and_then(|m| m.guess_language(Some(&name), None));
        buffer.set_language(language.as_ref());
        buffer.set_highlight_syntax(true);
        // O texto inicial não entra no desfazer (Ctrl+Z não apaga tudo).
        buffer.begin_not_undoable_action();
        buffer.set_text(&opened.text);
        buffer.end_not_undoable_action();
        buffer.place_cursor(&buffer.start_iter());

        let view = sourceview4::View::with_buffer(&buffer);
        view.set_monospace(true);
        view.set_show_line_numbers(true);
        view.set_highlight_current_line(true);
        view.set_auto_indent(true);
        view.set_wrap_mode(gtk::WrapMode::WordChar);
        view.set_left_margin(6);
        view.set_right_margin(6);
        if let Some(scheme) = crate::preview::style_scheme(&view) {
            buffer.set_style_scheme(Some(&scheme));
        }
        // Barra de busca (Ctrl+F): procura no texto da caixa, inclusive o
        // que ainda não foi salvo. Sem diferenciar maiúsculas; volta ao
        // começo depois do último resultado.
        let search_settings = sourceview4::SearchSettings::new();
        search_settings.set_case_sensitive(false);
        search_settings.set_wrap_around(true);
        let search_context = sourceview4::SearchContext::new(&buffer, Some(&search_settings));
        search_context.set_highlight(false);
        let search_entry = gtk::SearchEntry::new();
        search_entry.set_width_chars(32);
        let search_prev = gtk::Button::from_icon_name(Some("go-up-symbolic"), gtk::IconSize::Button);
        search_prev.set_tooltip_text(Some(tr!("Anterior (Shift+Enter)")));
        let search_next = gtk::Button::from_icon_name(Some("go-down-symbolic"), gtk::IconSize::Button);
        search_next.set_tooltip_text(Some(tr!("Próximo (Enter)")));
        let arrows = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        arrows.style_context().add_class("linked");
        arrows.pack_start(&search_prev, false, false, 0);
        arrows.pack_start(&search_next, false, false, 0);
        let search_label = gtk::Label::new(None);
        search_label.style_context().add_class("dim-label");
        let search_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        search_box.pack_start(&search_entry, false, false, 0);
        search_box.pack_start(&arrows, false, false, 0);
        search_box.pack_start(&search_label, false, false, 6);
        let search_bar = gtk::SearchBar::new();
        search_bar.add(&search_box);
        search_bar.connect_entry(&search_entry); // Esc no campo fecha a barra
        search_bar.set_show_close_button(true);

        let scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        scroll.add(&view);
        scroll.set_vexpand(true);

        // Rodapé: codificação, quebras de linha e posição do cursor.
        let footer = gtk::Box::new(gtk::Orientation::Horizontal, 18);
        footer.set_margin_start(12);
        footer.set_margin_end(12);
        footer.set_margin_top(4);
        footer.set_margin_bottom(4);
        let format_label = gtk::Label::new(None);
        format_label.style_context().add_class("dim-label");
        let position_label = gtk::Label::new(None);
        position_label.style_context().add_class("dim-label");
        footer.pack_start(&format_label, false, false, 0);
        footer.pack_end(&position_label, false, false, 0);

        let vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);
        vbox.pack_start(&toolbar, false, false, 0);
        vbox.pack_start(&changed_bar, false, false, 0);
        vbox.pack_start(&notice_bar, false, false, 0);
        vbox.pack_start(&error_bar, false, false, 0);
        vbox.pack_start(&search_bar, false, false, 0);
        vbox.pack_start(&scroll, true, true, 0);
        vbox.pack_start(&gtk::Separator::new(gtk::Orientation::Horizontal), false, false, 0);
        vbox.pack_start(&footer, false, false, 0);
        window.add(&vbox);

        let editor = Rc::new(Editor {
            window,
            view: view.clone(),
            buffer,
            opened: RefCell::new(opened),
            saving: Cell::new(false),
            check_pending: Cell::new(false),
            close_confirmed: Cell::new(false),
            close_after_save: Cell::new(false),
            inhibit_cookie: Cell::new(0),
            save_button,
            keep_copy_button,
            revert_button,
            search_button,
            search_bar,
            search_entry,
            search_prev,
            search_next,
            search_label,
            search_settings,
            search_context,
            changed_bar,
            notice_bar,
            notice_label,
            error_bar,
            error_label,
            reload_button,
            format_label,
            position_label,
            name,
            folder,
        });
        editor.connect_signals();
        editor.update_format();
        editor.update_position();
        editor.update_changed();
        editor.window.show_all();
        view.grab_focus();
        editor
    }

    fn connect_signals(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.buffer.connect_changed(move |_| {
            if let Some(this) = weak.upgrade() {
                this.schedule_check();
            }
        });
        let weak = Rc::downgrade(self);
        self.buffer.connect_cursor_position_notify(move |_| {
            if let Some(this) = weak.upgrade() {
                this.update_position();
                this.update_search_label();
            }
        });
        self.connect_search_signals();
        let weak = Rc::downgrade(self);
        self.save_button.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                this.save(SaveMode::Overwrite, None);
            }
        });
        let weak = Rc::downgrade(self);
        self.keep_copy_button.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                this.save(SaveMode::KeepCopy, None);
            }
        });
        let weak = Rc::downgrade(self);
        self.revert_button.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                this.revert();
            }
        });
        let weak = Rc::downgrade(self);
        self.error_bar.connect_response(move |bar, response| {
            let Some(this) = weak.upgrade() else { return };
            match response {
                gtk::ResponseType::Other(1) => {
                    gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD).set_text(&this.text());
                }
                gtk::ResponseType::Other(2) => this.reload(),
                _ => bar.hide(),
            }
        });
        // Ctrl+S salva, Ctrl+F busca, Ctrl+G / Ctrl+Shift+G vão ao
        // próximo / anterior. (O desfazer e o resto das teclas são do texto.)
        let weak = Rc::downgrade(self);
        self.window.connect_key_press_event(move |_, event| {
            use gdk::keys::constants as k;
            let ctrl = event.state().contains(gdk::ModifierType::CONTROL_MASK);
            let shift = event.state().contains(gdk::ModifierType::SHIFT_MASK);
            let key = event.keyval().to_lower();
            let Some(this) = weak.upgrade() else { return glib::Propagation::Proceed };
            if !ctrl {
                return glib::Propagation::Proceed;
            }
            if key == k::s {
                this.save(SaveMode::Overwrite, None);
            } else if key == k::f {
                this.open_search();
            } else if key == k::g {
                this.find(!shift);
            } else {
                return glib::Propagation::Proceed;
            }
            glib::Propagation::Stop
        });
        // Fechar com alterações pergunta antes (o X, Alt+F4, o menu da janela).
        let weak = Rc::downgrade(self);
        self.window.connect_delete_event(move |_, _| {
            let Some(this) = weak.upgrade() else { return glib::Propagation::Proceed };
            if this.close_confirmed.get() {
                return glib::Propagation::Proceed;
            }
            if this.saving.get() {
                // Termina de salvar primeiro; depois fecha (ou pergunta, se
                // ainda houver alteração). Se o salvamento falhar, fica.
                this.close_after_save.set(true);
                return glib::Propagation::Stop;
            }
            if !this.is_changed() {
                return glib::Propagation::Proceed;
            }
            this.ask_before_close();
            glib::Propagation::Stop
        });
        // A janela segura o editor até ser fechada.
        let keep = RefCell::new(Some(self.clone()));
        self.window.connect_destroy(move |_| {
            if let Some(this) = keep.borrow_mut().take() {
                this.set_inhibit(false);
            }
        });
    }

    fn connect_search_signals(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.search_button.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                this.open_search();
            }
        });
        let weak = Rc::downgrade(self);
        self.search_entry.connect_search_changed(move |_| {
            if let Some(this) = weak.upgrade() {
                this.search_text_changed();
            }
        });
        for (forward, button) in [(true, &self.search_next), (false, &self.search_prev)] {
            let weak = Rc::downgrade(self);
            button.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.find(forward);
                }
            });
        }
        // Enter: próximo. Shift+Enter: anterior.
        let weak = Rc::downgrade(self);
        self.search_entry.connect_key_press_event(move |_, event| {
            use gdk::keys::constants as k;
            let key = event.keyval();
            if key == k::Return || key == k::KP_Enter || key == k::ISO_Enter {
                let back = event.state().contains(gdk::ModifierType::SHIFT_MASK);
                if let Some(this) = weak.upgrade() {
                    this.find(!back);
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        // Barra fechada (Esc, X): tira o destaque e volta ao texto.
        let weak = Rc::downgrade(self);
        self.search_bar.connect_search_mode_enabled_notify(move |bar| {
            let Some(this) = weak.upgrade() else { return };
            let on = bar.is_search_mode();
            this.search_context.set_highlight(on);
            if !on {
                this.view.grab_focus();
            }
        });
        // A contagem chega aos poucos (e muda quando o texto muda).
        let weak = Rc::downgrade(self);
        self.search_context.connect_occurrences_count_notify(move |_| {
            if let Some(this) = weak.upgrade() {
                this.update_search_label();
            }
        });
    }

    /// Abre a barra de busca. Um trecho selecionado (de uma linha só)
    /// vira o texto buscado.
    fn open_search(&self) {
        if let Some((start, end)) = self.buffer.selection_bounds() {
            let selected = self.buffer.text(&start, &end, true).map(|t| t.to_string()).unwrap_or_default();
            if !selected.is_empty() && !selected.contains('\n') {
                self.search_entry.set_text(&selected);
            }
        }
        self.search_bar.set_search_mode(true);
        self.search_entry.grab_focus();
        self.search_entry.select_region(0, -1);
    }

    fn search_text_changed(&self) {
        let text = self.search_entry.text();
        self.search_settings.set_search_text((!text.is_empty()).then_some(text.as_str()));
        if !text.is_empty() {
            // Primeiro resultado a partir de onde o cursor está.
            let from = match self.buffer.selection_bounds() {
                Some((start, _)) => start,
                None => self.buffer.iter_at_offset(self.buffer.cursor_position()),
            };
            if let Some((start, end, _)) = self.search_context.forward(&from) {
                self.select_match(&start, &end);
            }
        }
        self.update_search_label();
    }

    /// Vai ao próximo (ou anterior) resultado, dando a volta no fim.
    fn find(&self, forward: bool) {
        if self.search_entry.text().is_empty() {
            self.open_search();
            return;
        }
        let cursor = self.buffer.iter_at_offset(self.buffer.cursor_position());
        let (start, end) = self.buffer.selection_bounds().unwrap_or((cursor, cursor));
        let found = if forward { self.search_context.forward(&end) } else { self.search_context.backward(&start) };
        if let Some((start, end, _)) = found {
            self.select_match(&start, &end);
        }
        self.update_search_label();
    }

    fn select_match(&self, start: &gtk::TextIter, end: &gtk::TextIter) {
        self.buffer.select_range(start, end);
        if let Some(insert) = self.buffer.get_insert() {
            self.view.scroll_to_mark(&insert, 0.2, false, 0.0, 0.5);
        }
    }

    /// "3 de 12", "12 resultados" ou "Nenhum resultado" (campo em vermelho).
    fn update_search_label(&self) {
        let style = self.search_entry.style_context();
        let text = self.search_entry.text();
        let count = self.search_context.occurrences_count();
        if text.is_empty() || count < 0 {
            // Sem busca, ou ainda contando.
            style.remove_class("error");
            self.search_label.set_text("");
            return;
        }
        if count == 0 {
            style.add_class("error");
            self.search_label.set_text(tr!("Nenhum resultado"));
            return;
        }
        style.remove_class("error");
        let position = self
            .buffer
            .selection_bounds()
            .map(|(start, end)| self.search_context.occurrence_position(&start, &end))
            .unwrap_or(0);
        if position > 0 {
            self.search_label.set_text(&tr!("{} de {}", position, count));
        } else {
            self.search_label.set_text(&trn!("{} resultado", "{} resultados", count));
        }
    }

    fn text(&self) -> String {
        let (start, end) = self.buffer.bounds();
        self.buffer.text(&start, &end, true).map(|t| t.to_string()).unwrap_or_default()
    }

    fn schedule_check(self: &Rc<Self>) {
        if self.check_pending.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        glib::timeout_add_local_once(std::time::Duration::from_millis(CHECK_DELAY_MS), move || {
            if let Some(this) = weak.upgrade() {
                this.check_pending.set(false);
                this.update_changed();
            }
        });
    }

    fn is_changed(&self) -> bool {
        self.opened.borrow().is_changed(&self.text())
    }

    /// "Você tem alterações não salvas": Salvar / Descartar / Voltar.
    /// Esc, o X do aviso ou qualquer outra saída dele contam como Voltar.
    fn ask_before_close(self: &Rc<Self>) {
        const DISCARD: gtk::ResponseType = gtk::ResponseType::Other(1);
        let dialog = gtk::MessageDialog::new(
            Some(&self.window),
            gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
            gtk::MessageType::Warning,
            gtk::ButtonsType::None,
            tr!("Você tem alterações não salvas"),
        );
        dialog.set_secondary_text(Some(&tr!("As alterações em “{}” ainda não foram gravadas.", self.name)));
        if let Some(b) = dialog.add_button(tr!("Descartar"), DISCARD).downcast_ref::<gtk::Button>() {
            b.style_context().add_class("destructive-action");
        }
        dialog.add_button(trc!("alteracoes-nao-salvas", "Voltar"), gtk::ResponseType::Cancel);
        if let Some(b) = dialog.add_button(tr!("Salvar"), gtk::ResponseType::Accept).downcast_ref::<gtk::Button>() {
            b.style_context().add_class("suggested-action");
        }
        // Enter = Voltar: a escolha que não mexe em nada.
        dialog.set_default_response(gtk::ResponseType::Cancel);
        let weak = Rc::downgrade(self);
        dialog.connect_response(move |dialog, response| {
            dialog.close();
            let Some(this) = weak.upgrade() else { return };
            match response {
                gtk::ResponseType::Accept => {
                    // Mesmas validações do Salvar; se falhar, a janela fica
                    // aberta com o erro e as alterações.
                    this.save(SaveMode::Overwrite, Some(Box::new(|this: &Rc<Editor>| this.close_if_saved())));
                }
                r if r == DISCARD => this.close_without_asking(),
                _ => {} // Voltar
            }
        });
        dialog.show();
    }

    /// Depois de salvar para fechar: fecha se tudo foi gravado; se o texto
    /// mudou durante o salvamento, pergunta de novo em vez de ficar parado.
    fn close_if_saved(self: &Rc<Self>) {
        if self.is_changed() {
            self.ask_before_close();
        } else {
            self.close_without_asking();
        }
    }

    fn close_without_asking(&self) {
        self.close_confirmed.set(true);
        self.window.close();
    }

    /// Enquanto houver alteração, pede ao sistema para adiar o
    /// encerramento da sessão (o sistema mostra o motivo e pode ignorar).
    fn set_inhibit(&self, on: bool) {
        let Some(app) = self.window.application() else { return };
        let cookie = self.inhibit_cookie.get();
        if on && cookie == 0 {
            let reason = tr!("Há alterações não salvas em “{}”", self.name);
            let c = app.inhibit(Some(&self.window), gtk::ApplicationInhibitFlags::LOGOUT, Some(&reason));
            self.inhibit_cookie.set(c);
        } else if !on && cookie != 0 {
            app.uninhibit(cookie);
            self.inhibit_cookie.set(0);
        }
    }

    /// Compara o texto com o arquivo e atualiza título, faixa e botões.
    fn update_changed(&self) {
        let changed = self.is_changed();
        self.set_inhibit(changed);
        let title = if changed {
            format!("• {} — {}", self.name, self.folder)
        } else {
            format!("{} — {}", self.name, self.folder)
        };
        self.window.set_title(&title);
        self.changed_bar.set_visible(changed);
        self.save_button.set_sensitive(changed && !self.saving.get());
        self.keep_copy_button.set_sensitive(changed && !self.saving.get());
        self.revert_button.set_sensitive(changed && !self.saving.get());
    }

    fn update_format(&self) {
        let opened = self.opened.borrow();
        let encoding = if opened.bom { tr!("UTF-8 com BOM") } else { "UTF-8" };
        let eol = match opened.eol {
            LineEnding::Crlf => "CRLF",
            LineEnding::Lf | LineEnding::None => "LF",
        };
        self.format_label.set_text(&format!("{encoding}  ·  {eol}"));
    }

    fn update_position(&self) {
        let iter = self.buffer.iter_at_offset(self.buffer.cursor_position());
        self.position_label
            .set_text(&tr!("Linha {}, coluna {}", iter.line() + 1, iter.line_offset() + 1));
    }

    /// Salva em segundo plano. Trabalha numa cópia do retrato do arquivo:
    /// se algo der errado, o retrato guardado continua valendo. `then`
    /// roda só se o salvamento der certo.
    fn save(self: &Rc<Self>, mode: SaveMode, then: Option<AfterSave>) {
        if self.saving.get() {
            return;
        }
        if !self.is_changed() {
            if let Some(then) = then {
                then(self);
            }
            return;
        }
        let mut working = self.opened.borrow().clone();
        let text = self.text();
        self.saving.set(true);
        self.notice_bar.hide();
        self.update_changed();
        let this = self.clone();
        glib::MainContext::default().spawn_local(async move {
            let result = gio::spawn_blocking(move || {
                let r = working.save(&text, mode);
                (working, r)
            })
            .await;
            this.saving.set(false);
            match result {
                Ok((saved, Ok(backup))) => {
                    *this.opened.borrow_mut() = saved;
                    this.error_bar.hide();
                    if let Some(backup) = backup {
                        let name = backup.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                        this.notice_label.set_text(&tr!("Cópia do original guardada como “{}”", name));
                        this.notice_bar.show();
                    }
                    // O texto pode ter mudado durante o salvamento.
                    this.update_changed();
                    if this.close_after_save.replace(false) {
                        this.close_if_saved();
                    } else if let Some(then) = then {
                        then(&this);
                    }
                    return;
                }
                Ok((_, Err(e))) => this.show_error(&e),
                Err(_) => this.show_error_text(tr!("Erro inesperado ao salvar")),
            }
            // Falhou: a janela fica, com o erro e as alterações.
            this.close_after_save.set(false);
            this.update_changed();
        });
    }

    fn show_error(&self, e: &SaveError) {
        self.reload_button.set_visible(*e == SaveError::Conflict);
        self.error_label.set_text(&tr!("Não foi salvo: {}", e.message()));
        self.error_bar.show();
    }

    fn show_error_text(&self, msg: &str) {
        self.reload_button.hide();
        self.error_label.set_text(msg);
        self.error_bar.show();
    }

    /// Troca o texto da caixa, como uma ação que o Ctrl+Z desfaz.
    fn replace_text(&self, text: &str) {
        let offset = self.buffer.cursor_position();
        self.buffer.begin_user_action();
        self.buffer.set_text(text);
        self.buffer.end_user_action();
        let len = self.buffer.char_count();
        self.buffer.place_cursor(&self.buffer.iter_at_offset(offset.min(len)));
    }

    /// "Cancelar alteração": volta ao conteúdo do arquivo.
    fn revert(&self) {
        let original = self.opened.borrow().text.clone();
        self.replace_text(&original);
        self.error_bar.hide();
    }

    /// Lê o arquivo de novo do disco (depois de um conflito).
    fn reload(self: &Rc<Self>) {
        let path = self.opened.borrow().path.clone();
        let this = self.clone();
        glib::MainContext::default().spawn_local(async move {
            match gio::spawn_blocking(move || editor::open(&path)).await {
                Ok(Ok(fresh)) => {
                    let text = fresh.text.clone();
                    *this.opened.borrow_mut() = fresh;
                    this.replace_text(&text);
                    this.update_format();
                    this.error_bar.hide();
                    this.update_changed();
                }
                Ok(Err(blocked)) => {
                    this.show_error_text(&tr!("Não é possível editar: {}", blocked.message()))
                }
                Err(_) => this.show_error_text(tr!("Erro inesperado ao abrir")),
            }
        });
    }
}

/// "nota (original).txt" para "nota.txt" (exemplo na dica do botão; se o
/// nome já existir, o salvamento numera: "nota (original 2).txt").
fn backup_example(path: &std::path::Path) -> String {
    editor::backup_path(path, 1).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
}
