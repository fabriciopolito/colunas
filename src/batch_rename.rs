//! Renomear vários itens de uma vez, a partir de um exemplo.
//!
//! Você renomeia o primeiro item do jeito que quer e o Colunas deduz a
//! regra para os outros, mostrando o resultado de todos antes de aplicar:
//!
//! - "IMG_4821" → "Praia_4821": troca "IMG" por "Praia" em todos;
//! - "IMG_4821" → "2023 IMG_4821": põe "2023 " antes de cada nome;
//! - "IMG_4821" → "Praia 4821": mantém o número de cada arquivo;
//! - "IMG_4821" → "Praia 01": numera em sequência (01, 02, 03...).
//!
//! A regra também pode ser escrita à mão (em "Avançado"), com as marcas
//! {nome}, {n}, {n:3}, {num}, {data}, {hora}, {camera} e {pasta}.
//! A extensão de cada arquivo é sempre mantida. Tudo se desfaz com Ctrl+Z.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gio, glib};

use crate::i18n::Lang;
use crate::item_view::Selected;
use crate::undo::{self, Op};
use crate::util;

// ----------------------------------------------------------------------
// Regras (sem interface; testadas no fim do arquivo)
// ----------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub enum Rule {
    /// Modelo com marcas ({nome}, {n}...); `start` é o primeiro número de {n}.
    Template { pattern: String, start: u32 },
    /// Troca um trecho por outro em todos os nomes.
    Replace { from: String, to: String },
}

/// Dados de um item usados pelas marcas do modelo.
#[derive(Clone, Default)]
pub struct Ctx {
    pub stem: String,
    pub n: u32,
    pub date: String,
    pub time: String,
    pub camera: String,
    pub folder: String,
}

/// Último número dentro do nome ("IMG_4821" → "4821").
fn last_number(s: &str) -> Option<(usize, String)> {
    let chars: Vec<char> = s.chars().collect();
    let mut end = chars.len();
    while end > 0 && !chars[end - 1].is_ascii_digit() {
        end -= 1;
    }
    if end == 0 {
        return None;
    }
    let mut start = end;
    while start > 0 && chars[start - 1].is_ascii_digit() {
        start -= 1;
    }
    let byte_start: usize = chars[..start].iter().map(|c| c.len_utf8()).sum();
    Some((byte_start, chars[start..end].iter().collect()))
}

/// Aplica o modelo a um item.
pub fn render(pattern: &str, ctx: &Ctx) -> String {
    let mut out = String::new();
    let mut rest = pattern;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else {
            out.push_str(&rest[open..]);
            rest = "";
            break;
        };
        let token = &after[..close];
        let value = match canonical_token(token) {
            "nome" => Some(ctx.stem.clone()),
            "n" => Some(ctx.n.to_string()),
            "num" => Some(last_number(&ctx.stem).map(|(_, n)| n).unwrap_or_default()),
            "data" => Some(ctx.date.clone()),
            "hora" => Some(ctx.time.clone()),
            "camera" | "câmera" => Some(ctx.camera.clone()),
            "pasta" => Some(ctx.folder.clone()),
            t => t
                .strip_prefix("n:")
                .and_then(|w| w.parse::<usize>().ok())
                .map(|w| format!("{:0width$}", ctx.n, width = w.min(9))),
        };
        match value {
            Some(v) => out.push_str(&v),
            None => {
                // Marca desconhecida: fica como foi escrita.
                out.push('{');
                out.push_str(token);
                out.push('}');
            }
        }
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    // Marcas vazias (ex.: foto sem câmera) não deixam espaços sobrando.
    let collapsed = out.split(' ').filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ");
    if out.starts_with(' ') || out.ends_with(' ') || out.contains("  ") {
        collapsed
    } else {
        out
    }
}

/// Marcas com nome próprio em cada idioma, na ordem de `Lang::ALL`. A
/// primeira (em português) é a usada por dentro. Todas funcionam em qualquer
/// idioma; a janela mostra as do idioma escolhido. Um mesmo nome pode servir a
/// vários idiomas ("{hora}"), mas nunca a duas marcas diferentes.
const TOKEN_NAMES: [[&str; Lang::ALL.len()]; 4] = [
    ["nome", "name", "nombre", "name", "nom", "nome", "имя", "名称", "名前"],
    ["data", "date", "fecha", "datum", "date", "data", "дата", "日期", "日付"],
    ["hora", "time", "hora", "uhrzeit", "heure", "ora", "время", "时间", "時刻"],
    ["pasta", "folder", "carpeta", "ordner", "dossier", "cartella", "папка", "文件夹", "フォルダー"],
];

/// Marca com o nome usado por dentro ("name" → "nome"); as outras ficam
/// como estão.
fn canonical_token(token: &str) -> &str {
    TOKEN_NAMES.iter().find(|names| names.contains(&token)).map(|names| names[0]).unwrap_or(token)
}

/// Modelo como mostrado na janela (marcas no idioma escolhido).
pub(crate) fn localized_pattern(pattern: &str) -> String {
    let lang = crate::i18n::current() as usize;
    TOKEN_NAMES
        .iter()
        .fold(pattern.to_string(), |out, names| out.replace(&format!("{{{}}}", names[0]), &format!("{{{}}}", names[lang])))
}

/// Modelo digitado na janela, com as marcas no nome usado por dentro.
fn canonical_pattern(pattern: &str) -> String {
    let mut out = pattern.to_string();
    for names in TOKEN_NAMES {
        for name in &names[1..] {
            out = out.replace(&format!("{{{name}}}"), &format!("{{{}}}", names[0]));
        }
    }
    out
}

/// Aplica a regra ao nome (sem extensão) de um item.
pub fn apply(rule: &Rule, ctx: &Ctx) -> String {
    match rule {
        Rule::Template { pattern, .. } => render(pattern, ctx),
        Rule::Replace { from, to } if !from.is_empty() => ctx.stem.replace(from.as_str(), to),
        Rule::Replace { .. } => ctx.stem.clone(),
    }
}

/// Deduz a regra a partir de um exemplo: `original` virou `new` (nomes sem
/// extensão). `others` são os nomes dos demais itens.
pub fn deduce(original: &str, new: &str, others: &[String]) -> Rule {
    let template = |pattern: String, start: u32| Rule::Template { pattern, start };
    if new == original {
        return template("{nome}".into(), 1);
    }
    // Acrescentou algo antes e/ou depois do nome. O nome antigo precisa
    // aparecer como palavra inteira ("a" não está "dentro" de "Viagem").
    if !original.is_empty() {
        let boundary = |c: Option<char>| c.map(|c| !c.is_alphanumeric()).unwrap_or(true);
        let found = new.match_indices(original).map(|(i, _)| i).find(|&i| {
            boundary(new[..i].chars().last()) && boundary(new[i + original.len()..].chars().next())
        });
        if let Some(idx) = found {
            let pattern = format!("{}{{nome}}{}", &new[..idx], &new[idx + original.len()..]);
            return template(pattern, 1);
        }
    }

    // Trocou um trecho (sem números) que também aparece nos outros nomes.
    let a: Vec<char> = original.chars().collect();
    let b: Vec<char> = new.chars().collect();
    let mut p = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    // Não corta um número pela metade ("IMG_482|1").
    while p > 0
        && a[p - 1].is_ascii_digit()
        && (a.get(p).is_some_and(|c| c.is_ascii_digit()) || b.get(p).is_some_and(|c| c.is_ascii_digit()))
    {
        p -= 1;
    }
    let max_s = a.len().min(b.len()) - p;
    let mut s = a.iter().rev().zip(b.iter().rev()).take_while(|(x, y)| x == y).count().min(max_s);
    while s > 0
        && a[a.len() - s].is_ascii_digit()
        && ((a.len() > s && a[a.len() - s - 1].is_ascii_digit()) || (b.len() > s && b[b.len() - s - 1].is_ascii_digit()))
    {
        s -= 1;
    }
    let from: String = a[p..a.len() - s].iter().collect();
    let to: String = b[p..b.len() - s].iter().collect();
    if !from.is_empty() && !from.chars().any(|c| c.is_ascii_digit()) && !to.chars().any(|c| c.is_ascii_digit()) {
        let matching = others.iter().filter(|o| o.contains(from.as_str())).count();
        if !others.is_empty() && matching * 2 >= others.len() {
            return Rule::Replace { from, to };
        }
    }

    // Manteve o número do arquivo ("IMG_4821" → "Praia 4821").
    if let Some((_, number)) = last_number(original) {
        if let Some(idx) = new.rfind(number.as_str()) {
            let pattern = format!("{}{{num}}{}", &new[..idx], &new[idx + number.len()..]);
            return template(pattern, 1);
        }
    }

    // Terminou com um número: vira contador ("Praia 01" → 01, 02, 03...).
    if let Some((idx, number)) = last_number(new) {
        let after = &new[idx + number.len()..];
        let pattern = format!("{}{{n:{}}}{}", &new[..idx], number.len(), after);
        let start = number.parse::<u32>().unwrap_or(1);
        return template(pattern, start);
    }

    // Senão: o mesmo nome para todos, numerado ("Praia 1", "Praia 2"...).
    template(format!("{new} {{n}}"), 1)
}

/// Frase que explica a regra para o usuário.
pub fn describe(rule: &Rule) -> String {
    match rule {
        Rule::Replace { from, to } if to.is_empty() => tr!("Tirar “{}” de todos os nomes", from),
        Rule::Replace { from, to } => tr!("Trocar “{}” por “{}” em todos os nomes", from, to),
        Rule::Template { pattern, .. } if pattern == "{nome}" => tr!("Nenhuma mudança").to_string(),
        Rule::Template { pattern, start } => {
            let mut parts = Vec::new();
            if let (Some(i), true) = (pattern.find("{nome}"), pattern != "{nome}") {
                let (before, after) = (&pattern[..i], &pattern[i + 6..]);
                if !before.is_empty() && !before.contains('{') {
                    parts.push(tr!("pôr “{}” antes do nome", before));
                }
                if !after.is_empty() && !after.contains('{') {
                    parts.push(tr!("pôr “{}” depois do nome", after));
                }
            }
            if pattern.contains("{num}") {
                parts.push(tr!("manter o número de cada arquivo").to_string());
            }
            if pattern.contains("{n}") || pattern.contains("{n:") {
                parts.push(tr!("numerar em sequência a partir de {}", start));
            }
            if pattern.contains("{data}") {
                parts.push(tr!("usar a data (da foto, ou da modificação)").to_string());
            }
            if parts.is_empty() {
                tr!("Modelo: {}", localized_pattern(pattern))
            } else {
                crate::i18n::upper_first(&parts.join(", "))
            }
        }
    }
}

// ----------------------------------------------------------------------
// Janela
// ----------------------------------------------------------------------

struct Item {
    file: gio::File,
    dir: Option<gio::File>,
    name: String,
    stem: String,
    ext: String,
    mtime: i64,
    ctx: Ctx,
}

const COL_STATUS: u32 = 0; // ícone de aviso
const COL_OLD: u32 = 1;
const COL_NEW: u32 = 2;
const COL_TIP: u32 = 3;

struct Dialog {
    items: RefCell<Vec<Item>>,
    rule: RefCell<Rule>,
    example: gtk::Entry,
    explanation: gtk::Label,
    pattern: gtk::Entry,
    start: gtk::SpinButton,
    from: gtk::Entry,
    to: gtk::Entry,
    kind: gtk::ComboBoxText,
    order: gtk::ComboBoxText,
    store: gtk::ListStore,
    summary: gtk::Label,
    apply_button: gtk::Widget,
    /// Nomes que já existem em cada pasta (para avisar de conflitos).
    existing: RefCell<HashMap<String, HashSet<String>>>,
    /// Evita laços ao preencher os campos por código.
    updating: Cell<bool>,
    /// Novos nomes calculados (vazio se houver erro).
    plan: RefCell<Vec<(gio::File, String)>>,
}

/// Abre a janela de renomear em lote. `on_done` recebe os itens renomeados.
pub fn show(parent: Option<&gtk::Window>, selection: Vec<Selected>, on_done: impl Fn(Vec<gio::File>) + 'static) {
    if selection.len() < 2 {
        return;
    }
    let mut items: Vec<Item> = selection
        .iter()
        .map(|s| {
            let name = util::file_name(&s.file);
            let is_dir = s.is_dir();
            let (stem, ext) = util::split_extension(&name, is_dir);
            let dir = s.file.parent();
            let folder = dir.as_ref().map(util::file_name).unwrap_or_default();
            let mtime = s.info.modification_date_time().map(|d| d.to_unix()).unwrap_or(0);
            let (date, time) = s
                .info
                .modification_date_time()
                .and_then(|d| d.to_local().ok())
                .map(|d| {
                    (
                        d.format("%Y-%m-%d").map(|x| x.to_string()).unwrap_or_default(),
                        d.format("%Hh%M").map(|x| x.to_string()).unwrap_or_default(),
                    )
                })
                .unwrap_or_default();
            Item {
                file: s.file.clone(),
                dir,
                name,
                stem: stem.clone(),
                ext,
                mtime,
                ctx: Ctx { stem, n: 0, date, time, camera: String::new(), folder },
            }
        })
        .collect();
    items.sort_by(|a, b| util::natural_cmp(&a.name, &b.name));

    let dialog = gtk::Dialog::with_buttons(
        Some(&trn!("Renomear {} item", "Renomear {} itens", items.len())),
        parent,
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        &[(tr!("Cancelar"), gtk::ResponseType::Cancel), (tr!("Renomear"), gtk::ResponseType::Accept)],
    );
    dialog.set_default_size(760, 560);
    dialog.set_default_response(gtk::ResponseType::Accept);
    let apply_button = dialog
        .widget_for_response(gtk::ResponseType::Accept)
        .expect("botão Renomear");
    apply_button.style_context().add_class("suggested-action");

    let content = dialog.content_area();
    content.set_spacing(8);
    content.set_margin_start(12);
    content.set_margin_end(12);
    content.set_margin_top(12);
    content.set_margin_bottom(6);

    let intro = gtk::Label::new(Some(tr!("Renomeie o primeiro item do jeito que quer; os outros seguem o exemplo:")));
    intro.set_xalign(0.0);
    content.pack_start(&intro, false, false, 0);

    let example = gtk::Entry::new();
    example.set_activates_default(true);
    content.pack_start(&example, false, false, 0);

    let explanation = gtk::Label::new(None);
    explanation.set_xalign(0.0);
    explanation.set_line_wrap(true);
    explanation.style_context().add_class("dim-label");
    content.pack_start(&explanation, false, false, 0);

    // ---- Avançado: modelo ou substituição, ordem e número inicial ----
    let kind = gtk::ComboBoxText::new();
    kind.append(Some("modelo"), tr!("Modelo"));
    kind.append(Some("trocar"), tr!("Trocar texto"));
    let pattern = gtk::Entry::new();
    pattern.set_hexpand(true);
    pattern.set_tooltip_text(Some(tr!(
        "Marcas: {nome} nome atual · {n} número em sequência ({n:3} = 001) · \
         {num} número que já está no nome · {data} data da foto ou da modificação · \
         {hora} hora · {camera} câmera · {pasta} nome da pasta"
    )));
    let start = gtk::SpinButton::with_range(0.0, 999_999.0, 1.0);
    start.set_value(1.0);
    let from = gtk::Entry::new();
    from.set_hexpand(true);
    let to = gtk::Entry::new();
    to.set_hexpand(true);
    let order = gtk::ComboBoxText::new();
    order.append(Some("nome"), tr!("Por nome"));
    order.append(Some("data"), tr!("Por data (foto ou modificação)"));
    order.set_active_id(Some("nome"));

    let template_box = gtk::Grid::new();
    template_box.set_column_spacing(8);
    template_box.set_row_spacing(6);
    let l = gtk::Label::new(Some(tr!("Modelo:")));
    l.set_xalign(1.0);
    template_box.attach(&l, 0, 0, 1, 1);
    template_box.attach(&pattern, 1, 0, 1, 1);
    let l = gtk::Label::new(Some(tr!("Começar em:")));
    l.set_xalign(1.0);
    template_box.attach(&l, 0, 1, 1, 1);
    start.set_halign(gtk::Align::Start);
    template_box.attach(&start, 1, 1, 1, 1);
    let replace_box = gtk::Grid::new();
    replace_box.set_column_spacing(8);
    replace_box.set_row_spacing(6);
    let l = gtk::Label::new(Some(tr!("Trocar:")));
    l.set_xalign(1.0);
    replace_box.attach(&l, 0, 0, 1, 1);
    replace_box.attach(&from, 1, 0, 1, 1);
    let l = gtk::Label::new(Some(tr!("por:")));
    l.set_xalign(1.0);
    replace_box.attach(&l, 0, 1, 1, 1);
    replace_box.attach(&to, 1, 1, 1, 1);
    let rule_stack = gtk::Stack::new();
    rule_stack.set_vhomogeneous(false);
    rule_stack.add_named(&template_box, "modelo");
    rule_stack.add_named(&replace_box, "trocar");

    let advanced_grid = gtk::Grid::new();
    advanced_grid.set_column_spacing(8);
    advanced_grid.set_row_spacing(6);
    advanced_grid.set_margin_top(6);
    advanced_grid.set_margin_start(12);
    let l = gtk::Label::new(Some(tr!("Regra:")));
    l.set_xalign(1.0);
    advanced_grid.attach(&l, 0, 0, 1, 1);
    kind.set_halign(gtk::Align::Start);
    advanced_grid.attach(&kind, 1, 0, 1, 1);
    advanced_grid.attach(&rule_stack, 0, 1, 2, 1);
    let l = gtk::Label::new(Some(tr!("Ordem:")));
    l.set_xalign(1.0);
    advanced_grid.attach(&l, 0, 2, 1, 1);
    order.set_halign(gtk::Align::Start);
    advanced_grid.attach(&order, 1, 2, 1, 1);
    let advanced = gtk::Expander::new(Some(tr!("Avançado")));
    advanced.add(&advanced_grid);
    content.pack_start(&advanced, false, false, 0);

    // ---- Prévia ----
    let store = gtk::ListStore::new(&[
        glib::Type::STRING,
        glib::Type::STRING,
        glib::Type::STRING,
        glib::Type::STRING,
    ]);
    let tree = gtk::TreeView::with_model(&store);
    tree.set_tooltip_column(COL_TIP as i32);
    tree.selection().set_mode(gtk::SelectionMode::None);
    let column = gtk::TreeViewColumn::new();
    column.set_title(tr!("Nome atual"));
    column.set_expand(true);
    column.set_resizable(true);
    let status = gtk::CellRendererPixbuf::new();
    CellLayoutExt::pack_start(&column, &status, false);
    CellLayoutExt::add_attribute(&column, &status, "icon-name", COL_STATUS as i32);
    let old_renderer = gtk::CellRendererText::new();
    old_renderer.set_property("ellipsize", gtk::pango::EllipsizeMode::Middle);
    CellLayoutExt::pack_start(&column, &old_renderer, true);
    CellLayoutExt::add_attribute(&column, &old_renderer, "text", COL_OLD as i32);
    tree.append_column(&column);
    let column = gtk::TreeViewColumn::new();
    column.set_title(tr!("Novo nome"));
    column.set_expand(true);
    column.set_resizable(true);
    let new_renderer = gtk::CellRendererText::new();
    new_renderer.set_property("ellipsize", gtk::pango::EllipsizeMode::Middle);
    CellLayoutExt::pack_start(&column, &new_renderer, true);
    CellLayoutExt::add_attribute(&column, &new_renderer, "markup", COL_NEW as i32);
    tree.append_column(&column);
    let scrolled = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    scrolled.set_shadow_type(gtk::ShadowType::In);
    scrolled.set_vexpand(true);
    scrolled.add(&tree);
    content.pack_start(&scrolled, true, true, 0);

    let summary = gtk::Label::new(None);
    summary.set_xalign(0.0);
    content.pack_start(&summary, false, false, 0);

    let first_name = items[0].name.clone();
    let first_stem_chars = items[0].stem.chars().count() as i32;
    let this = Rc::new(Dialog {
        items: RefCell::new(items),
        rule: RefCell::new(Rule::Template { pattern: "{nome}".into(), start: 1 }),
        example: example.clone(),
        explanation,
        pattern: pattern.clone(),
        start: start.clone(),
        from: from.clone(),
        to: to.clone(),
        kind: kind.clone(),
        order: order.clone(),
        store,
        summary,
        apply_button,
        existing: RefCell::new(HashMap::new()),
        updating: Cell::new(false),
        plan: RefCell::new(Vec::new()),
    });

    // ---- Sinais ----
    let t = this.clone();
    example.connect_changed(move |_| t.example_changed());
    let t = this.clone();
    pattern.connect_changed(move |_| t.manual_changed());
    let t = this.clone();
    start.connect_value_changed(move |_| t.manual_changed());
    let t = this.clone();
    from.connect_changed(move |_| t.manual_changed());
    let t = this.clone();
    to.connect_changed(move |_| t.manual_changed());
    let t = this.clone();
    let stack = rule_stack.clone();
    kind.connect_changed(move |k| {
        if let Some(id) = k.active_id() {
            stack.set_visible_child_name(&id);
        }
        t.manual_changed();
    });
    let t = this.clone();
    order.connect_changed(move |_| t.reorder());

    let t = this.clone();
    let on_done = Rc::new(on_done);
    dialog.connect_response(move |d, response| {
        if response != gtk::ResponseType::Accept {
            d.close();
            return;
        }
        let plan = t.plan.borrow().clone();
        if plan.is_empty() {
            return;
        }
        d.close();
        let parent = d.transient_for();
        let on_done = on_done.clone();
        run(parent, plan, move |renamed| on_done(renamed));
    });

    dialog.show_all();
    rule_stack.set_visible_child_name("modelo");
    this.updating.set(true);
    example.set_text(&first_name);
    kind.set_active_id(Some("modelo"));
    this.updating.set(false);
    example.grab_focus();
    example.select_region(0, first_stem_chars);
    this.refresh();
    this.load_extras();
}

impl Dialog {
    /// O usuário mexeu no exemplo: deduz a regra de novo.
    fn example_changed(&self) {
        if self.updating.get() {
            return;
        }
        let rule = {
            let items = self.items.borrow();
            let first = &items[0];
            let text = self.example.text().to_string();
            // A extensão do exemplo não entra na regra (cada arquivo mantém
            // a sua).
            let new_stem = if !first.ext.is_empty() && text.ends_with(&first.ext) {
                text[..text.len() - first.ext.len()].to_string()
            } else {
                text
            };
            let others: Vec<String> = items[1..].iter().map(|i| i.stem.clone()).collect();
            deduce(&first.stem, &new_stem, &others)
        };
        self.set_rule_fields(&rule);
        *self.rule.borrow_mut() = rule;
        self.refresh();
    }

    /// Mostra a regra deduzida nos campos de "Avançado".
    fn set_rule_fields(&self, rule: &Rule) {
        self.updating.set(true);
        match rule {
            Rule::Template { pattern, start } => {
                self.kind.set_active_id(Some("modelo"));
                self.pattern.set_text(&localized_pattern(pattern));
                self.start.set_value(*start as f64);
            }
            Rule::Replace { from, to } => {
                self.kind.set_active_id(Some("trocar"));
                self.from.set_text(from);
                self.to.set_text(to);
            }
        }
        self.updating.set(false);
    }

    /// O usuário mexeu nos campos de "Avançado": a regra vem deles.
    fn manual_changed(&self) {
        if self.updating.get() {
            return;
        }
        let rule = if self.kind.active_id().as_deref() == Some("trocar") {
            Rule::Replace { from: self.from.text().to_string(), to: self.to.text().to_string() }
        } else {
            Rule::Template { pattern: canonical_pattern(&self.pattern.text()), start: self.start.value() as u32 }
        };
        *self.rule.borrow_mut() = rule;
        // O exemplo passa a mostrar o resultado do primeiro item.
        self.refresh();
        let first_new = self.plan_names().first().cloned().unwrap_or_default();
        self.updating.set(true);
        self.example.set_text(&first_new);
        self.updating.set(false);
    }

    fn reorder(&self) {
        let by_date = self.order.active_id().as_deref() == Some("data");
        {
            let mut items = self.items.borrow_mut();
            if by_date {
                items.sort_by(|a, b| {
                    let ka = (a.ctx.date.clone(), a.ctx.time.clone(), a.mtime);
                    let kb = (b.ctx.date.clone(), b.ctx.time.clone(), b.mtime);
                    ka.cmp(&kb).then_with(|| util::natural_cmp(&a.name, &b.name))
                });
            } else {
                items.sort_by(|a, b| util::natural_cmp(&a.name, &b.name));
            }
        }
        self.refresh();
    }

    /// Novo nome completo de cada item, na ordem da lista.
    fn plan_names(&self) -> Vec<String> {
        let rule = self.rule.borrow().clone();
        let start = match &rule {
            Rule::Template { start, .. } => *start,
            Rule::Replace { .. } => 1,
        };
        self.items
            .borrow()
            .iter()
            .enumerate()
            .map(|(i, item)| {
                let mut ctx = item.ctx.clone();
                ctx.n = start + i as u32;
                let stem = apply(&rule, &ctx);
                format!("{}{}", stem.trim(), item.ext)
            })
            .collect()
    }

    /// Recalcula a prévia, os avisos e o botão Renomear.
    fn refresh(&self) {
        let rule = self.rule.borrow().clone();
        self.explanation.set_text(&describe(&rule));
        let names = self.plan_names();
        let items = self.items.borrow();
        let existing = self.existing.borrow();

        // Nomes atuais dos itens (por pasta): esses lugares vão ser liberados.
        let mut own: HashSet<(String, String)> = HashSet::new();
        for item in items.iter() {
            own.insert((dir_key(&item.dir), item.name.clone()));
        }
        let mut seen: HashMap<(String, String), usize> = HashMap::new();
        for (item, name) in items.iter().zip(&names) {
            *seen.entry((dir_key(&item.dir), name.clone())).or_default() += 1;
        }

        self.store.clear();
        let mut changes = 0;
        let mut problems = 0;
        let mut plan = Vec::new();
        for (item, name) in items.iter().zip(&names) {
            let key = (dir_key(&item.dir), name.clone());
            let problem = if name.trim().is_empty() || name == &item.ext {
                Some(tr!("O nome ficaria vazio"))
            } else if name.contains('/') {
                Some(tr!("O nome não pode ter “/”"))
            } else if seen.get(&key).copied().unwrap_or(0) > 1 {
                Some(tr!("Dois itens ficariam com este nome"))
            } else if *name != item.name
                && !own.contains(&key)
                && existing.get(&key.0).map(|set| set.contains(name)).unwrap_or(false)
            {
                Some(tr!("Já existe outro item com este nome na pasta"))
            } else {
                None
            };
            let escaped = glib::markup_escape_text(name).to_string();
            let (icon, markup, tip) = match problem {
                Some(p) => {
                    problems += 1;
                    ("dialog-warning-symbolic", format!("<b>{escaped}</b>"), p.to_string())
                }
                None if *name == item.name => ("", format!("<i>{escaped}</i>"), tr!("Sem mudança").to_string()),
                None => {
                    changes += 1;
                    plan.push((item.file.clone(), name.clone()));
                    ("", escaped, String::new())
                }
            };
            self.store.insert_with_values(
                None,
                &[
                    (COL_STATUS, &icon),
                    (COL_OLD, &item.name),
                    (COL_NEW, &markup),
                    (COL_TIP, &tip),
                ],
            );
        }
        let ok = problems == 0 && changes > 0;
        self.apply_button.set_sensitive(ok);
        self.summary.set_text(&if problems > 0 {
            trn!(
                "{} item com problema (passe o mouse no aviso). Ajuste o exemplo.",
                "{} itens com problema (passe o mouse no aviso). Ajuste o exemplo.",
                problems
            )
        } else if changes == 0 {
            tr!("Nenhum nome muda.").to_string()
        } else {
            trn!("{} item será renomeado.", "{} itens serão renomeados.", changes)
        });
        *self.plan.borrow_mut() = if ok { plan } else { Vec::new() };
    }

    /// Numa thread: dados das fotos (data, câmera) e nomes já existentes
    /// nas pastas. Quando chegam, a prévia é refeita.
    fn load_extras(self: &Rc<Self>) {
        let jobs: Vec<(String, Option<std::path::PathBuf>)> = self
            .items
            .borrow()
            .iter()
            .map(|item| (item.file.uri().to_string(), item.file.path()))
            .collect();
        let dirs: Vec<(String, std::path::PathBuf)> = {
            let mut seen = HashSet::new();
            self.items
                .borrow()
                .iter()
                .filter_map(|i| i.dir.as_ref())
                .filter_map(|d| d.path().map(|p| (d.uri().to_string(), p)))
                .filter(|(k, _)| seen.insert(k.clone()))
                .collect()
        };
        let weak = Rc::downgrade(self);
        glib::MainContext::default().spawn_local(async move {
            let result = gio::spawn_blocking(move || {
                let photos: Vec<(String, Option<(String, String)>, Option<String>)> = jobs
                    .into_iter()
                    .map(|(uri, path)| match path {
                        Some(p) if is_photo(&p) => {
                            let (date, camera) = crate::photo_info::date_and_camera(&p);
                            (uri, date, camera)
                        }
                        _ => (uri, None, None),
                    })
                    .collect();
                let names: HashMap<String, HashSet<String>> = dirs
                    .into_iter()
                    .map(|(key, path)| {
                        let set = std::fs::read_dir(&path)
                            .map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect())
                            .unwrap_or_default();
                        (key, set)
                    })
                    .collect();
                (photos, names)
            })
            .await;
            let (Some(this), Ok((photos, names))) = (weak.upgrade(), result) else { return };
            {
                let mut items = this.items.borrow_mut();
                // A lista pode ter sido reordenada: acha cada item pelo endereço.
                for (uri, date, camera) in photos {
                    if let Some(item) = items.iter_mut().find(|i| i.file.uri() == uri) {
                        if let Some((d, t)) = date {
                            item.ctx.date = d;
                            item.ctx.time = t;
                        }
                        if let Some(c) = camera {
                            item.ctx.camera = c;
                        }
                    }
                }
            }
            *this.existing.borrow_mut() = names;
            this.refresh();
        });
    }
}

fn dir_key(dir: &Option<gio::File>) -> String {
    dir.as_ref().map(|d| d.uri().to_string()).unwrap_or_default()
}

fn is_photo(path: &std::path::Path) -> bool {
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    matches!(ext.as_str(), "jpg" | "jpeg" | "tif" | "tiff" | "heic" | "heif" | "png" | "webp" | "dng" | "cr2" | "nef" | "arw")
}

// ----------------------------------------------------------------------
// Aplicar
// ----------------------------------------------------------------------

/// Renomeia todos. Quando um item vai ficar com o nome atual de outro do
/// grupo (ex.: trocar "a" com "b"), passa antes por um nome provisório.
/// Tudo fica num único "Desfazer Renomear".
fn run(parent: Option<gtk::Window>, plan: Vec<(gio::File, String)>, on_done: impl FnOnce(Vec<gio::File>) + 'static) {
    glib::MainContext::default().spawn_local(async move {
        let current: HashSet<(String, String)> = plan
            .iter()
            .map(|(f, _)| (dir_key(&f.parent()), util::file_name(f)))
            .collect();
        let needs_temp = plan.iter().any(|(f, name)| current.contains(&(dir_key(&f.parent()), name.clone())));

        let mut ops: Vec<Op> = Vec::new();
        let mut error: Option<String> = None;
        let mut working: Vec<(gio::File, String)> = Vec::new();

        if needs_temp {
            for (i, (file, name)) in plan.iter().enumerate() {
                let temp = format!(".colunas-renomeando-{}-{i}", std::process::id());
                match file.set_display_name_future(&temp, glib::Priority::DEFAULT).await {
                    Ok(moved) => {
                        ops.push(Op::Rename { from: file.clone(), to: moved.clone() });
                        working.push((moved, name.clone()));
                    }
                    Err(err) => {
                        error = Some(tr!("“{}”: {}", util::file_name(file), err.message()));
                        break;
                    }
                }
            }
        } else {
            working = plan.clone();
        }

        let mut renamed = Vec::new();
        if error.is_none() {
            for (file, name) in &working {
                match file.set_display_name_future(name, glib::Priority::DEFAULT).await {
                    Ok(new_file) => {
                        ops.push(Op::Rename { from: file.clone(), to: new_file.clone() });
                        renamed.push(new_file);
                    }
                    Err(err) => {
                        error = Some(tr!("“{}”: {}", name, err.message()));
                        break;
                    }
                }
            }
        }
        if !ops.is_empty() {
            undo::record(Op::Group(ops));
        }
        if !renamed.is_empty() {
            crate::file_ops::log_quick(crate::oplog::Kind::Rename, &renamed);
        }
        if let Some(message) = error {
            util::show_error(
                parent.as_ref(),
                tr!("Nem todos os itens foram renomeados"),
                &tr!(
                    "{}\n\nUse Desfazer{} para voltar os que já mudaram.",
                    message,
                    crate::keymap::hint("win.undo")
                ),
            );
        }
        on_done(renamed);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn others(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn ctx(stem: &str, n: u32) -> Ctx {
        Ctx { stem: stem.into(), n, date: "2023-01-05".into(), ..Default::default() }
    }

    #[test]
    fn trocar_prefixo() {
        let rule = deduce("IMG_4821", "Praia_4821", &others(&["IMG_4822", "IMG_4830"]));
        assert_eq!(rule, Rule::Replace { from: "IMG".into(), to: "Praia".into() });
        assert_eq!(apply(&rule, &ctx("IMG_4830", 3)), "Praia_4830");
    }

    #[test]
    fn nao_corta_numero() {
        // "IMG_482" não pode virar a parte trocada só porque os nomes
        // começam igual.
        let rule = deduce("IMG_4821", "Praia 01", &others(&["IMG_4822", "IMG_4823"]));
        assert_eq!(rule, Rule::Template { pattern: "Praia {n:2}".into(), start: 1 });
        assert_eq!(apply(&rule, &ctx("IMG_4830", 10)), "Praia 10");
    }

    #[test]
    fn acrescentar_antes() {
        let rule = deduce("relatorio", "2023 relatorio", &others(&["contrato"]));
        assert_eq!(rule, Rule::Template { pattern: "2023 {nome}".into(), start: 1 });
        assert_eq!(apply(&rule, &ctx("contrato", 2)), "2023 contrato");
    }

    #[test]
    fn manter_numero() {
        let rule = deduce("DSC0001", "Festa 0001", &others(&["P1000231"]));
        assert_eq!(rule, Rule::Template { pattern: "Festa {num}".into(), start: 1 });
        assert_eq!(apply(&rule, &ctx("P1000231", 2)), "Festa 1000231");
    }

    #[test]
    fn modelo_com_marcas() {
        let c = Ctx { stem: "x".into(), n: 7, date: "2023-01-05".into(), camera: String::new(), ..Default::default() };
        assert_eq!(render("{data} {camera} {n:3}", &c), "2023-01-05 007");
        assert_eq!(render("{desconhecida}-{n}", &c), "{desconhecida}-7");
    }

    #[test]
    fn mesmo_nome_numerado() {
        let rule = deduce("a", "Viagem", &others(&["b"]));
        assert_eq!(rule, Rule::Template { pattern: "Viagem {n}".into(), start: 1 });
    }

    #[test]
    fn marcas_em_todos_os_idiomas() {
        // Nenhum nome serve a duas marcas, nem às que não mudam de idioma.
        let mut seen: Vec<(&str, usize)> = Vec::new();
        for (i, names) in TOKEN_NAMES.iter().enumerate() {
            for name in names {
                assert!(!["camera", "n", "num"].contains(name), "{name}");
                assert!(!seen.iter().any(|(n, j)| n == name && *j != i), "{name} em duas marcas");
                seen.push((name, i));
            }
        }
        // As de todos os idiomas funcionam sempre, seja qual for o da janela.
        let c = Ctx {
            stem: "praia".into(),
            n: 7,
            date: "2023-01-05".into(),
            time: "14-05".into(),
            folder: "Fotos".into(),
            camera: "X100".into(),
            ..Default::default()
        };
        for k in 0..Lang::ALL.len() {
            let [name, date, time, folder] = TOKEN_NAMES.map(|names| names[k]);
            let typed = format!("{{{name}}} {{{date}}} {{{time}}} {{{folder}}} {{camera}} {{n:3}}");
            assert_eq!(render(&typed, &c), "praia 2023-01-05 14-05 Fotos X100 007");
            assert_eq!(canonical_pattern(&typed), "{nome} {data} {hora} {pasta} {camera} {n:3}");
        }
    }
}
