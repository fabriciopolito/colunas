//! O que fazer quando o destino já tem um item com o mesmo nome.
//!
//! A pergunta é feita durante a operação, item por item, na janela
//! "Item já existe":
//!
//! - **Arquivos:** Substituir, Substituir se mais antigo (só troca se o
//!   existente for mais antigo que o novo; senão, pula), Manter ambos (o
//!   novo ganha um número no nome), Pular ou Cancelar a operação.
//! - **Pastas:** Mesclar (junta o conteúdo; itens repetidos lá dentro são
//!   perguntados de novo), Substituir (a pasta existente vai para a
//!   Lixeira), Manter ambos, Pular ou Cancelar.
//! - **Uma pasta e um arquivo com o mesmo nome:** Substituir (o existente
//!   vai para a Lixeira), Manter ambos, Pular ou Cancelar.
//!
//! "Fazer o mesmo nos próximos conflitos" vale até o fim da operação,
//! separado para arquivos e para pastas. Um item ser pasta e o outro
//! arquivo é sempre perguntado.
//!
//! A pergunta vem da thread de trabalho: ela pede à interface para mostrar
//! a janela e espera a resposta (cancelar a operação fecha a janela).

use std::sync::mpsc;
use std::time::Duration;

use gtk::prelude::*;
use gtk::{gio, glib};

use crate::jobs::Progress;
use crate::util;

/// O que o usuário escolheu.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Choice {
    Replace,
    ReplaceIfOlder,
    KeepBoth,
    Skip,
    Merge,
}

/// Como copiar/mover para o destino escolhido.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    /// O destino não existe.
    Fresh,
    /// Arquivo por cima de arquivo.
    Overwrite,
    /// Manda o existente para a Lixeira antes (pasta, ou tipos diferentes).
    TrashFirst,
    /// Junta pasta com pasta.
    Merge,
}

pub enum Resolution {
    /// Seguir para este destino (pode ser outro nome, em "Manter ambos").
    Go(gio::File, Action),
    Skip,
    /// Cancelar a operação inteira.
    Cancel,
}

/// Que tipo de conflito é.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Shape {
    Files,
    Folders,
    Mixed,
}

/// Decide o que fazer, dada a escolha. `src_newer`: o novo é mais recente
/// que o existente.
fn decide(choice: Choice, shape: Shape, src_newer: bool) -> Option<Action> {
    match (choice, shape) {
        (Choice::Skip, _) => None,
        (Choice::KeepBoth, _) => Some(Action::Fresh), // com outro nome
        (Choice::Merge, Shape::Folders) => Some(Action::Merge),
        (Choice::Replace, Shape::Files) => Some(Action::Overwrite),
        (Choice::ReplaceIfOlder, Shape::Files) if src_newer => Some(Action::Overwrite),
        (Choice::ReplaceIfOlder, _) => None,
        (Choice::Replace, _) => Some(Action::TrashFirst),
        // Mesclar só existe para pastas; por segurança, pula.
        (Choice::Merge, _) => None,
    }
}

/// O item existente (`dst`) é a própria origem ou uma pasta que a contém?
/// Ex.: mover “Fotos/Fotos” para junto da “Fotos” de fora. Nesse caso,
/// substituir ou mesclar levaria a origem junto: só “Manter ambos” e “Pular”.
/// Atalhos no meio do caminho são resolvidos (mas não o último nome: trocar
/// um atalho não apaga aquilo para onde ele aponta).
pub fn contains_source(src: &gio::File, dst: &gio::File) -> bool {
    if dst.equal(src) || src.has_prefix(dst) {
        return true;
    }
    let real = |f: &gio::File| {
        let path = f.path()?;
        let parent = std::fs::canonicalize(path.parent()?).ok()?;
        Some(parent.join(path.file_name()?))
    };
    match (real(src), real(dst)) {
        (Some(s), Some(d)) => s.starts_with(&d),
        _ => false,
    }
}

/// Escolhas que trocam ou mexem no item existente.
fn touches_existing(choice: Choice) -> bool {
    matches!(choice, Choice::Replace | Choice::ReplaceIfOlder | Choice::Merge)
}

/// Dados de um lado do conflito (podem cruzar threads).
#[derive(Clone, Debug)]
struct Side {
    is_dir: bool,
    size: u64,
    /// Quantos itens a pasta tem (até 9999).
    items: u32,
    mtime: i64,
    content_type: String,
}

impl Side {
    fn query(file: &gio::File, c: &gio::Cancellable) -> Option<Side> {
        let info = file
            .query_info(
                "standard::type,standard::size,standard::content-type,time::modified",
                gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
                Some(c),
            )
            .ok()?;
        let is_dir = info.file_type() == gio::FileType::Directory;
        let mut items = 0;
        if is_dir {
            if let Ok(en) = file.enumerate_children("standard::name", gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS, Some(c)) {
                while items < 9999 && matches!(en.next_file(Some(c)), Ok(Some(_))) {
                    items += 1;
                }
            }
        }
        Some(Side {
            is_dir,
            size: info.size().max(0) as u64,
            items,
            mtime: info.attribute_uint64("time::modified") as i64,
            content_type: info.content_type().map(|s| s.to_string()).unwrap_or_default(),
        })
    }
}

struct Question {
    name: String,
    folder: String,
    shape: Shape,
    src: Side,
    dst: Side,
    /// O existente contém a origem: substituir e mesclar ficam desativados.
    protected: bool,
}

/// Resolve os conflitos de uma operação, lembrando o "fazer o mesmo".
pub struct Resolver {
    parent: Option<glib::SendWeakRef<gtk::Window>>,
    /// Mesclar pastas faz sentido (não faz para atalhos).
    allow_merge: bool,
    files: Option<Choice>,
    folders: Option<Choice>,
}

impl Resolver {
    pub fn new(parent: Option<&gtk::Window>, allow_merge: bool) -> Self {
        Resolver {
            parent: parent.map(|w| glib::SendWeakRef::from(w.downgrade())),
            allow_merge,
            files: None,
            folders: None,
        }
    }

    /// Para os testes: respostas prontas, sem janela.
    #[cfg(test)]
    pub fn with_choices(files: Choice, folders: Choice) -> Self {
        Resolver { parent: None, allow_merge: true, files: Some(files), folders: Some(folders) }
    }

    /// Roda na thread de trabalho. Sem conflito, segue para `dst`.
    pub fn resolve(&mut self, src: &gio::File, dst: &gio::File, c: &gio::Cancellable, p: &Progress) -> Resolution {
        let Some(dst_side) = Side::query(dst, c) else {
            return Resolution::Go(dst.clone(), Action::Fresh);
        };
        let Some(src_side) = Side::query(src, c) else {
            // A origem sumiu: deixa a cópia falhar com a mensagem certa.
            return Resolution::Go(dst.clone(), Action::Fresh);
        };
        let shape = match (src_side.is_dir, dst_side.is_dir) {
            (true, true) if self.allow_merge => Shape::Folders,
            (false, false) => Shape::Files,
            (true, true) => Shape::Files, // atalhos: pasta é tratada como item
            _ => Shape::Mixed,
        };
        let src_newer = src_side.mtime > dst_side.mtime;
        let protected = contains_source(src, dst);

        let remembered = match shape {
            Shape::Files => self.files,
            Shape::Folders => self.folders,
            Shape::Mixed => None,
        };
        // "Fazer o mesmo" com Substituir/Mesclar não vale aqui: pergunta.
        let remembered = remembered.filter(|&c| !(protected && touches_existing(c)));
        let choice = match remembered {
            Some(choice) => choice,
            None => {
                let q = Question {
                    name: util::file_name(dst),
                    folder: dst.parent().map(|d| util::friendly_dir_name(&d)).unwrap_or_default(),
                    shape,
                    src: src_side,
                    dst: dst_side,
                    protected,
                };
                let before = std::mem::replace(
                    &mut *p.current.lock().unwrap(),
                    tr!("Esperando sua decisão sobre “{}”…", q.name),
                );
                let answer = self.ask(q, c);
                *p.current.lock().unwrap() = before;
                let Some((choice, apply_all)) = answer else { return Resolution::Cancel };
                if apply_all {
                    match shape {
                        Shape::Files => self.files = Some(choice),
                        Shape::Folders => self.folders = Some(choice),
                        Shape::Mixed => {}
                    }
                }
                choice
            }
        };
        // Os botões já vêm desativados; por segurança, pula mesmo assim.
        if protected && touches_existing(choice) {
            return Resolution::Skip;
        }

        match decide(choice, shape, src_newer) {
            None => Resolution::Skip,
            Some(Action::Fresh) => {
                let dir = dst.parent().unwrap_or_else(|| dst.clone());
                Resolution::Go(keep_both_name(&dir, &util::file_name(dst)), Action::Fresh)
            }
            Some(action) => Resolution::Go(dst.clone(), action),
        }
    }

    /// Pede à interface para perguntar e espera a resposta. `None`:
    /// cancelar (pela janela ou pela operação).
    fn ask(&self, q: Question, c: &gio::Cancellable) -> Option<(Choice, bool)> {
        // Nos testes não há janela: perguntar é o mesmo que cancelar.
        if cfg!(test) {
            return None;
        }
        let (tx, rx) = mpsc::channel();
        let parent = self.parent.clone();
        let cancellable = c.clone();
        glib::MainContext::default().invoke(move || {
            let parent = parent.and_then(|p| p.upgrade());
            show_dialog(parent, q, cancellable, move |answer| {
                let _ = tx.send(answer);
            });
        });
        loop {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(answer) => return answer,
                Err(mpsc::RecvTimeoutError::Timeout) if !c.is_cancelled() => {}
                Err(_) => return None,
            }
        }
    }
}

/// "foto.jpg" → "foto 2.jpg", "foto 3.jpg"... ("Manter ambos")
pub fn keep_both_name(dir: &gio::File, name: &str) -> gio::File {
    let is_dir = dir.child(name).query_file_type(gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE)
        == gio::FileType::Directory;
    let (stem, ext) = util::split_extension(name, is_dir);
    util::unique_child(dir, &format!("{stem} 2{ext}"), |n| format!("{stem} {}{ext}", n + 1))
}

// ----------------------------------------------------------------------
// A janela "Item já existe"
// ----------------------------------------------------------------------

const R_SKIP: u16 = 1;
const R_KEEP: u16 = 2;
const R_REPLACE: u16 = 3;
const R_IF_OLDER: u16 = 4;
const R_MERGE: u16 = 5;

fn show_dialog(
    parent: Option<gtk::Window>,
    q: Question,
    cancellable: gio::Cancellable,
    reply: impl FnOnce(Option<(Choice, bool)>) + 'static,
) {
    let dialog = gtk::Dialog::new();
    dialog.set_title(tr!("Item já existe"));
    dialog.set_transient_for(util::live_parent(parent.as_ref()));
    dialog.set_modal(true);
    dialog.set_resizable(false);
    dialog.set_icon_name(Some("system-file-manager"));

    let (primary, secondary) = match q.shape {
        Shape::Files => (
            tr!("Já existe um arquivo chamado “{}” em “{}”.", q.name, q.folder),
            tr!("“Substituir” troca o arquivo existente pelo novo. “Substituir se mais antigo” \
             só troca se o existente for mais antigo; senão, pula. “Manter ambos” dá um \
             número ao nome do novo."),
        ),
        Shape::Folders => (
            tr!("Já existe uma pasta chamada “{}” em “{}”.", q.name, q.folder),
            tr!("“Mesclar” junta o conteúdo das duas: se lá dentro houver itens com o mesmo \
             nome, você escolhe de novo. “Substituir” manda a pasta existente para a \
             Lixeira e põe a nova no lugar."),
        ),
        Shape::Mixed => (
            tr!("Já existe um item chamado “{}” em “{}”.", q.name, q.folder),
            tr!("Um deles é pasta e o outro é arquivo. “Substituir” manda o existente para \
             a Lixeira e põe o novo no lugar."),
        ),
    };
    let secondary = if q.protected {
        tr!("O item existente é o próprio item que está sendo copiado ou movido, ou uma pasta \
         que o contém. Substituir ou mesclar apagaria o que você quer guardar, por isso essas \
         opções estão desativadas. Use “Manter ambos” ou “Pular”.")
    } else {
        secondary
    };

    let icon = gtk::Image::from_icon_name(Some("dialog-warning"), gtk::IconSize::Dialog);
    icon.set_valign(gtk::Align::Start);
    let title = gtk::Label::new(None);
    title.set_markup(&format!("<b><big>{}</big></b>", glib::markup_escape_text(&primary)));
    title.set_xalign(0.0);
    title.set_line_wrap(true);
    title.set_max_width_chars(52);
    let text = gtk::Label::new(Some(secondary));
    text.set_xalign(0.0);
    text.set_line_wrap(true);
    text.set_max_width_chars(60);

    // Comparação: existente × novo.
    let grid = gtk::Grid::new();
    grid.set_column_spacing(12);
    grid.set_row_spacing(10);
    grid.set_margin_top(6);
    let rows = [(tr!("Existente"), &q.dst, q.dst.mtime > q.src.mtime), (trc!("item-em-conflito", "Novo"), &q.src, q.src.mtime > q.dst.mtime)];
    for (i, (label, side, newer)) in rows.into_iter().enumerate() {
        let gicon = if side.is_dir {
            gio::ThemedIcon::new("folder").upcast::<gio::Icon>()
        } else {
            gio::content_type_get_icon(&side.content_type)
        };
        let image = gtk::Image::from_gicon(&gicon, gtk::IconSize::Dnd);
        let name = gtk::Label::new(None);
        name.set_markup(&format!("<b>{label}</b>"));
        name.set_xalign(0.0);
        let detail = gtk::Label::new(None);
        detail.set_markup(&side_text(side, newer));
        detail.set_xalign(0.0);
        detail.style_context().add_class("dim-label");
        let texts = gtk::Box::new(gtk::Orientation::Vertical, 2);
        texts.pack_start(&name, false, false, 0);
        texts.pack_start(&detail, false, false, 0);
        texts.set_valign(gtk::Align::Center);
        grid.attach(&image, 0, i as i32, 1, 1);
        grid.attach(&texts, 1, i as i32, 1, 1);
    }

    let apply_all = gtk::CheckButton::with_label(match q.shape {
        Shape::Folders => tr!("Fazer o mesmo com as próximas pastas repetidas desta operação"),
        _ => tr!("Fazer o mesmo com os próximos arquivos repetidos desta operação"),
    });
    apply_all.set_margin_top(6);

    let right = gtk::Box::new(gtk::Orientation::Vertical, 8);
    right.pack_start(&title, false, false, 0);
    right.pack_start(&text, false, false, 0);
    right.pack_start(&grid, false, false, 0);
    if q.shape != Shape::Mixed {
        right.pack_start(&apply_all, false, false, 0);
    }
    let hbox = gtk::Box::new(gtk::Orientation::Horizontal, 14);
    hbox.set_margin_top(12);
    hbox.set_margin_bottom(12);
    hbox.set_margin_start(14);
    hbox.set_margin_end(14);
    hbox.pack_start(&icon, false, false, 0);
    hbox.pack_start(&right, true, true, 0);
    dialog.content_area().pack_start(&hbox, true, true, 0);

    dialog.add_button(tr!("Cancelar"), gtk::ResponseType::Cancel);
    dialog.add_button(tr!("Pular"), gtk::ResponseType::Other(R_SKIP));
    dialog.add_button(tr!("Manter ambos"), gtk::ResponseType::Other(R_KEEP));
    let default = match q.shape {
        Shape::Files => {
            dialog.add_button(tr!("Substituir se mais antigo"), gtk::ResponseType::Other(R_IF_OLDER));
            dialog.add_button(tr!("Substituir"), gtk::ResponseType::Other(R_REPLACE));
            R_KEEP
        }
        Shape::Folders => {
            dialog.add_button(tr!("Substituir"), gtk::ResponseType::Other(R_REPLACE));
            let merge = dialog.add_button(tr!("Mesclar"), gtk::ResponseType::Other(R_MERGE));
            if q.protected {
                R_KEEP
            } else {
                merge.style_context().add_class("suggested-action");
                R_MERGE
            }
        }
        Shape::Mixed => {
            dialog.add_button(tr!("Substituir"), gtk::ResponseType::Other(R_REPLACE));
            R_KEEP
        }
    };
    if q.protected {
        for r in [R_REPLACE, R_IF_OLDER, R_MERGE] {
            dialog.set_response_sensitive(gtk::ResponseType::Other(r), false);
        }
    }
    dialog.set_default_response(gtk::ResponseType::Other(default));

    // A operação foi cancelada (na janela de operações): fecha a pergunta.
    let weak = dialog.downgrade();
    glib::timeout_add_local(Duration::from_millis(200), move || match weak.upgrade() {
        Some(d) if cancellable.is_cancelled() => {
            d.response(gtk::ResponseType::Cancel);
            glib::ControlFlow::Break
        }
        Some(_) => glib::ControlFlow::Continue,
        None => glib::ControlFlow::Break,
    });

    let reply = std::cell::RefCell::new(Some(reply));
    dialog.connect_response(move |d, response| {
        let choice = match response {
            gtk::ResponseType::Other(R_SKIP) => Some(Choice::Skip),
            gtk::ResponseType::Other(R_KEEP) => Some(Choice::KeepBoth),
            gtk::ResponseType::Other(R_REPLACE) => Some(Choice::Replace),
            gtk::ResponseType::Other(R_IF_OLDER) => Some(Choice::ReplaceIfOlder),
            gtk::ResponseType::Other(R_MERGE) => Some(Choice::Merge),
            _ => None,
        };
        let all = apply_all.is_active();
        if let Some(reply) = reply.borrow_mut().take() {
            reply(choice.map(|c| (c, all)));
        }
        // destroy (e não close): fechar pelo X também chega aqui.
        unsafe { d.destroy() };
    });
    dialog.show_all();
    // Na frente da janela "Operações de arquivo", e não atrás dela.
    crate::jobs::register_question(dialog.upcast_ref(), parent.as_ref());
}

/// "12,3 MB · modificado Hoje às 14:05 · mais novo"
fn side_text(side: &Side, newer: bool) -> String {
    let size = if side.is_dir {
        match side.items {
            0 => tr!("Pasta vazia").to_string(),
            9999 => tr!("Pasta com mais de 9999 itens").to_string(),
            n => trn!("Pasta com {} item", "Pasta com {} itens", n),
        }
    } else {
        util::format_size(side.size)
    };
    let mut text = glib::markup_escape_text(&size).to_string();
    if let Ok(dt) = glib::DateTime::from_unix_utc(side.mtime) {
        // "hoje às 14:05" em minúsculas; datas comuns ("Nov 21") ficam como são.
        let when = util::format_date_relative(&dt)
            .map(|s| s.to_lowercase_first())
            .unwrap_or_else(|| util::format_date_short(&dt));
        text.push_str(&tr!(" · modificado {}", glib::markup_escape_text(&when)));
    }
    if newer {
        text.push_str(tr!(" · <b>mais novo</b>"));
    }
    text
}

trait LowerFirst {
    fn to_lowercase_first(&self) -> String;
}

impl LowerFirst for String {
    /// "Hoje às 14:05" → "hoje às 14:05" (datas como "21/11/2026" ficam iguais).
    fn to_lowercase_first(&self) -> String {
        let mut chars = self.chars();
        match chars.next() {
            Some(first) => first.to_lowercase().chain(chars).collect(),
            None => String::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decisions() {
        assert_eq!(decide(Choice::Replace, Shape::Files, false), Some(Action::Overwrite));
        assert_eq!(decide(Choice::ReplaceIfOlder, Shape::Files, true), Some(Action::Overwrite));
        assert_eq!(decide(Choice::ReplaceIfOlder, Shape::Files, false), None);
        assert_eq!(decide(Choice::Replace, Shape::Folders, false), Some(Action::TrashFirst));
        assert_eq!(decide(Choice::Replace, Shape::Mixed, false), Some(Action::TrashFirst));
        assert_eq!(decide(Choice::Merge, Shape::Folders, false), Some(Action::Merge));
        assert_eq!(decide(Choice::Merge, Shape::Mixed, false), None);
        assert_eq!(decide(Choice::KeepBoth, Shape::Folders, false), Some(Action::Fresh));
        assert_eq!(decide(Choice::Skip, Shape::Files, true), None);
    }

    #[test]
    fn detects_destination_that_contains_source() {
        let f = |p: &str| gio::File::for_path(p);
        assert!(contains_source(&f("/a/Fotos/Fotos"), &f("/a/Fotos")));
        assert!(contains_source(&f("/a/Fotos/x/y"), &f("/a/Fotos")));
        assert!(contains_source(&f("/a/Fotos"), &f("/a/Fotos")));
        assert!(!contains_source(&f("/a/Fotos2/Fotos"), &f("/a/Fotos")));
        assert!(!contains_source(&f("/b/Fotos"), &f("/a/Fotos")));
        assert!(!contains_source(&f("/a"), &f("/a/Fotos")));
    }

    #[test]
    fn lowercase_first() {
        assert_eq!("Hoje às 14:05".to_string().to_lowercase_first(), "hoje às 14:05");
        assert_eq!("21/11/2026".to_string().to_lowercase_first(), "21/11/2026");
    }
}
