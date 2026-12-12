//! Seção "Permissões" da janela de propriedades: quem pode fazer o quê com
//! o item, em linguagem simples ("Ler e alterar", "Somente ler"...), e uma
//! caixa "Permitir executar como programa" para arquivos.
//!
//! - Só o dono do item (ou o administrador) pode mudar as permissões, e só
//!   em discos que aceitam a mudança; nos outros casos as opções aparecem
//!   desativadas, com o motivo explicado.
//! - Cada mudança vale na hora. Se o sistema recusar, a escolha volta ao
//!   que estava e o erro aparece logo abaixo.
//! - O `chmod` equivalente aparece discreto no rodapé, para quem conhece.
//! - Bits especiais (setuid, setgid, sticky) nunca são alterados aqui.

use std::cell::Cell;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gio, glib, pango};

/// Leitura, escrita e execução, nesta ordem de bits, para uma classe.
const R: u32 = 4;
const W: u32 = 2;
const X: u32 = 1;

/// Dono, grupo e outros: deslocamento dos bits de cada um no modo.
const SHIFTS: [u32; 3] = [6, 3, 0];

/// Bits rwx de uma classe.
fn bits(mode: u32, shift: u32) -> u32 {
    (mode >> shift) & 7
}

fn with_bits(mode: u32, shift: u32, b: u32) -> u32 {
    (mode & !(7 << shift)) | ((b & 7) << shift)
}

/// Opção do menu que corresponde aos bits, ou "custom" para combinações
/// que as opções simples não descrevem.
fn choice_of(b: u32, is_dir: bool) -> &'static str {
    if is_dir {
        match b {
            7 => "rw",
            5 => "r",
            0 => "none",
            _ => "custom",
        }
    } else {
        match b & (R | W) {
            6 => "rw",
            4 => "r",
            0 => "none",
            _ => "custom",
        }
    }
}

/// Bits novos de uma classe ao escolher uma opção. Em arquivos, a execução
/// fica como estava (some só se a leitura sumir); em pastas, "entrar na
/// pasta" acompanha a leitura.
fn bits_for(choice: &str, old: u32, is_dir: bool) -> u32 {
    if is_dir {
        match choice {
            "rw" => R | W | X,
            "r" => R | X,
            _ => 0,
        }
    } else {
        let rw = match choice {
            "rw" => R | W,
            "r" => R,
            _ => 0,
        };
        if rw & R != 0 {
            rw | (old & X)
        } else {
            rw
        }
    }
}

/// Liga ou desliga a execução: ao ligar, vale para quem pode ler (no mínimo
/// o dono); ao desligar, para todos.
fn set_exec(mode: u32, on: bool) -> u32 {
    let mut m = mode & !0o111;
    if on {
        for shift in SHIFTS {
            if bits(mode, shift) & R != 0 {
                m |= X << shift;
            }
        }
        if m & 0o111 == 0 {
            m |= X << 6;
        }
    }
    m
}

/// "chmod 644" ou, com bits especiais, "chmod 1777".
fn chmod_text(mode: u32) -> String {
    format!("chmod {}", octal_text(mode))
}

/// "644" ou, com bits especiais, "1777".
pub fn octal_text(mode: u32) -> String {
    if mode & 0o7000 != 0 {
        format!("{:04o}", mode & 0o7777)
    } else {
        format!("{:03o}", mode & 0o777)
    }
}

/// "rw-r--r--", mostrado na dica da opção "Combinação especial".
fn rwx(b: u32) -> String {
    [(R, 'r'), (W, 'w'), (X, 'x')]
        .iter()
        .map(|&(bit, c)| if b & bit != 0 { c } else { '-' })
        .collect()
}

/// Permissões no estilo do terminal (`ls -l`), como "-rwxr-xr-x" ou
/// "drwxrwxrwt": tipo do item e os nove bits, com setuid/setgid/sticky.
pub fn ls_mode(mode: u32) -> String {
    let kind = match mode & 0o170000 {
        0o040000 => 'd',
        0o120000 => 'l',
        0o020000 => 'c',
        0o060000 => 'b',
        0o010000 => 'p',
        0o140000 => 's',
        _ => '-',
    };
    let mut s = String::with_capacity(10);
    s.push(kind);
    // (deslocamento da classe, bit especial, letra com x, letra sem x)
    for (shift, special, on, off) in [(6, 0o4000, 's', 'S'), (3, 0o2000, 's', 'S'), (0, 0o1000, 't', 'T')] {
        let b = (mode >> shift) & 0o7;
        s.push(if b & R != 0 { 'r' } else { '-' });
        s.push(if b & W != 0 { 'w' } else { '-' });
        s.push(match (mode & special != 0, b & X != 0) {
            (true, true) => on,
            (true, false) => off,
            (false, true) => 'x',
            (false, false) => '-',
        });
    }
    s
}

/// O que se pode fazer com o item, como na linha "Você pode".
pub fn access_text(info: &gio::FileInfo) -> &'static str {
    match (info.boolean("access::can-read"), info.boolean("access::can-write")) {
        (true, true) => tr!("Ler e alterar"),
        (true, false) => tr!("Somente ler"),
        (false, true) => tr!("Somente alterar"),
        (false, false) => tr!("Nada (sem acesso)"),
    }
}

/// Monta a seção dentro de `expander` (que fica oculto se o item não tem
/// permissões no estilo Unix). `changed` é chamado após cada mudança feita.
/// Como mostrar um dono ou grupo: o nome, se o local o informa. Num
/// servidor (sftp, smb...), que só manda o número, o número com a
/// indicação de que é do servidor; ele nunca é traduzido pelos usuários
/// deste computador, que podem ter outro dono com o mesmo número.
fn who(name: Option<&str>, id: Option<u32>, native: bool) -> Option<String> {
    match (name.filter(|n| !n.is_empty()), id) {
        (Some(name), _) => Some(name.to_string()),
        (None, Some(id)) if !native => Some(tr!("{} (número no servidor)", id)),
        _ => None,
    }
}

fn id_of(info: &gio::FileInfo, attr: &str) -> Option<u32> {
    info.has_attribute(attr).then(|| info.attribute_uint32(attr))
}

/// O dono, para mostrar (ver `who`).
pub fn owner_text(file: &gio::File, info: &gio::FileInfo) -> Option<String> {
    let name = info
        .attribute_string("owner::user-real")
        .filter(|s| !s.is_empty())
        .or_else(|| info.attribute_string("owner::user"));
    who(name.as_deref(), id_of(info, "unix::uid"), file.is_native())
}

/// O grupo, para mostrar (ver `who`).
pub fn group_text(file: &gio::File, info: &gio::FileInfo) -> Option<String> {
    let name = info.attribute_string("owner::group");
    who(name.as_deref(), id_of(info, "unix::gid"), file.is_native())
}

pub fn setup(expander: &gtk::Expander, file: gio::File, info: &gio::FileInfo, changed: impl Fn() + 'static) {
    if !info.has_attribute("unix::mode") {
        return;
    }
    let kind = info.file_type();
    let is_dir = kind == gio::FileType::Directory;
    let mode = Rc::new(Cell::new(info.attribute_uint32("unix::mode") & 0o7777));

    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 8);
    vbox.set_margin_top(6);

    let grid = gtk::Grid::new();
    grid.set_column_spacing(12);
    grid.set_row_spacing(6);
    vbox.pack_start(&grid, false, false, 0);

    let owner_name = info
        .attribute_string("owner::user-real")
        .filter(|s| !s.is_empty())
        .or_else(|| info.attribute_string("owner::user"))
        .map(|s| s.to_string())
        .unwrap_or_default();
    let is_mine = file.is_native() && info.attribute_uint32("unix::uid") == unsafe { libc::geteuid() };

    let owner_title = if is_mine {
        tr!("Você (dono)").to_string()
    } else {
        match owner_text(&file, info) {
            Some(owner) => tr!("Dono ({})", owner),
            None => tr!("Dono").to_string(),
        }
    };
    let group_title = match group_text(&file, info) {
        Some(group) => tr!("Grupo ({})", group),
        None => tr!("Grupo").to_string(),
    };
    let titles = [owner_title, group_title, tr!("Todos os outros").to_string()];

    let mut combos = Vec::new();
    for (row, title) in titles.iter().enumerate() {
        let key = gtk::Label::new(Some(title));
        key.style_context().add_class("dim-label");
        key.set_xalign(1.0);
        key.set_ellipsize(pango::EllipsizeMode::Middle);
        key.set_max_width_chars(18);
        let combo = gtk::ComboBoxText::new();
        combo.set_hexpand(true);
        grid.attach(&key, 0, row as i32, 1, 1);
        grid.attach(&combo, 1, row as i32, 1, 1);
        combos.push(combo);
    }

    let exec = gtk::CheckButton::with_label(tr!("Permitir executar como programa"));
    exec.set_tooltip_text(Some(tr!("Necessário para rodar scripts e programas baixados")));
    if !is_dir {
        vbox.pack_start(&exec, false, false, 0);
    }

    let error = gtk::Label::new(None);
    error.set_xalign(0.0);
    error.set_line_wrap(true);
    error.set_max_width_chars(40);
    error.set_no_show_all(true);
    vbox.pack_start(&error, false, false, 0);

    // Rodapé: o motivo de não poder mudar (à esquerda) e o chmod (à direita).
    let footer = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let reason = gtk::Label::new(None);
    reason.set_xalign(0.0);
    reason.set_line_wrap(true);
    reason.set_max_width_chars(32);
    reason.style_context().add_class("dim-label");
    reason.set_no_show_all(true);
    let chmod = gtk::Label::new(None);
    chmod.style_context().add_class("dim-label");
    chmod.set_selectable(true);
    chmod.set_valign(gtk::Align::End);
    chmod.set_tooltip_text(Some(tr!("Comando equivalente no terminal")));
    let attrs = pango::AttrList::new();
    attrs.insert(pango::AttrString::new_family("monospace"));
    attrs.insert(pango::AttrFloat::new_scale(pango::SCALE_SMALL));
    chmod.set_attributes(Some(&attrs));
    footer.pack_start(&reason, true, true, 0);
    footer.pack_end(&chmod, false, false, 0);
    vbox.pack_start(&footer, false, false, 0);

    expander.add(&vbox);
    vbox.show_all();
    expander.show();

    // Mostra `mode` nos controles sem tratar isso como escolha do usuário.
    let updating = Rc::new(Cell::new(false));
    let sync = {
        let (combos, exec, chmod, updating) = (combos.clone(), exec.clone(), chmod.clone(), updating.clone());
        Rc::new(move |m: u32| {
            updating.set(true);
            for (combo, shift) in combos.iter().zip(SHIFTS) {
                let b = bits(m, shift);
                let id = choice_of(b, is_dir);
                // A opção "Combinação especial" só existe enquanto for a atual.
                combo.remove_all();
                if is_dir {
                    combo.append(Some("rw"), tr!("Ver e alterar o conteúdo"));
                    combo.append(Some("r"), tr!("Somente ver o conteúdo"));
                } else {
                    combo.append(Some("rw"), tr!("Ler e alterar"));
                    combo.append(Some("r"), tr!("Somente ler"));
                }
                combo.append(Some("none"), tr!("Nenhum acesso"));
                if id == "custom" {
                    combo.append(Some("custom"), tr!("Combinação especial"));
                    combo.set_tooltip_text(Some(&rwx(b)));
                } else {
                    combo.set_tooltip_text(None);
                }
                combo.set_active_id(Some(id));
            }
            exec.set_active(m & 0o111 != 0);
            chmod.set_text(&chmod_text(m));
            updating.set(false);
        })
    };
    sync(mode.get());

    // Aplica um modo novo; se o sistema recusar, volta ao anterior.
    let changed = Rc::new(changed);
    let apply = {
        let (file, mode, sync, error) = (file.clone(), mode.clone(), sync.clone(), error.clone());
        Rc::new(move |new: u32| {
            let old = mode.get();
            if new == old {
                return;
            }
            mode.set(new);
            sync(new);
            error.hide();
            let (file, mode, sync, error, changed) =
                (file.clone(), mode.clone(), sync.clone(), error.clone(), changed.clone());
            glib::MainContext::default().spawn_local(async move {
                let fi = gio::FileInfo::new();
                fi.set_attribute_uint32("unix::mode", new);
                let result = file
                    .set_attributes_future(&fi, gio::FileQueryInfoFlags::NONE, glib::Priority::DEFAULT)
                    .await;
                match result {
                    Ok(_) => changed(),
                    Err(err) => {
                        if mode.get() == new {
                            mode.set(old);
                            sync(old);
                        }
                        error.set_markup(&format!(
                            "<span foreground=\"#e01b24\">{}</span>",
                            glib::markup_escape_text(&tr!("Não foi possível mudar: {}", err.message()))
                        ));
                        error.show();
                    }
                }
            });
        })
    };

    for (combo, shift) in combos.iter().zip(SHIFTS) {
        let (mode, apply, updating) = (mode.clone(), apply.clone(), updating.clone());
        combo.connect_changed(move |c| {
            if updating.get() {
                return;
            }
            let Some(id) = c.active_id() else { return };
            if id == "custom" {
                return;
            }
            let m = mode.get();
            apply(with_bits(m, shift, bits_for(&id, bits(m, shift), is_dir)));
        });
    }
    {
        let (mode, apply, updating) = (mode.clone(), apply.clone(), updating.clone());
        exec.connect_toggled(move |c| {
            if !updating.get() {
                apply(set_exec(mode.get(), c.is_active()));
            }
        });
    }

    // Validação: só o dono (ou o administrador) muda permissões, e só se o
    // disco aceitar. Até a resposta, os controles ficam desativados.
    let controls: Vec<gtk::Widget> = combos
        .iter()
        .map(|c| c.clone().upcast())
        .chain(std::iter::once(exec.clone().upcast()))
        .collect();
    for w in &controls {
        w.set_sensitive(false);
    }
    glib::MainContext::default().spawn_local(async move {
        let why_not = why_cannot_change(&file, kind, is_mine, &owner_name).await;
        match why_not {
            None => controls.iter().for_each(|w| w.set_sensitive(true)),
            Some(text) => {
                reason.set_text(&text);
                reason.show();
            }
        }
    });
}

/// Motivo, em linguagem simples, de o usuário não poder mudar as
/// permissões; `None` se ele pode.
async fn why_cannot_change(file: &gio::File, kind: gio::FileType, is_mine: bool, owner_name: &str) -> Option<String> {
    // A regra de cada local vem primeiro: em admin://, por exemplo, a mudança
    // seria feita como root, sem nenhuma outra conferência.
    if let Some(refusal) = crate::location::file_refusal(file, kind, crate::location::Op::Permissions) {
        return Some(crate::location::reason(refusal).to_string());
    }
    let settable = file
        .query_settable_attributes(gio::Cancellable::NONE)
        .ok()
        .and_then(|list| list.lookup("unix::mode"))
        .is_some();
    if !settable {
        return Some(tr!("Este local não permite mudar as permissões.").to_string());
    }
    let readonly = file
        .query_filesystem_info_future("filesystem::readonly", glib::Priority::DEFAULT)
        .await
        .map(|fs| fs.boolean("filesystem::readonly"))
        .unwrap_or(false);
    if readonly {
        return Some(tr!("O disco está protegido contra alterações (somente leitura).").to_string());
    }
    // Em servidores remotos, o número do dono é o do servidor: quem decide é ele.
    let is_root = unsafe { libc::geteuid() } == 0;
    if file.is_native() && !is_mine && !is_root {
        return Some(if owner_name.is_empty() {
            tr!("Só o dono ou um administrador pode mudar as permissões.").to_string()
        } else {
            tr!("Só {} (o dono) ou um administrador pode mudar as permissões.", owner_name)
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dono_e_grupo_sem_nome_no_servidor() {
        // Com nome: o nome, em qualquer local.
        assert_eq!(who(Some("ana"), Some(1000), true).as_deref(), Some("ana"));
        assert_eq!(who(Some("u7929"), Some(7929), false).as_deref(), Some("u7929"));
        // Servidor sem nome (sftp): o número, dito que é do servidor.
        assert_eq!(who(None, Some(792986831), false).as_deref(), Some("792986831 (número no servidor)"));
        assert_eq!(who(Some(""), Some(48), false).as_deref(), Some("48 (número no servidor)"));
        // Local sem nome e sem número: como antes, nada.
        assert_eq!(who(None, Some(1234), true), None);
        assert_eq!(who(None, None, false), None);
    }

    #[test]
    fn arquivo_comum() {
        let m = 0o644;
        assert_eq!(choice_of(bits(m, 6), false), "rw");
        assert_eq!(choice_of(bits(m, 3), false), "r");
        assert_eq!(chmod_text(m), "chmod 644");
        // Tirar o acesso dos outros mantém o resto.
        assert_eq!(with_bits(m, 0, bits_for("none", bits(m, 0), false)), 0o640);
    }

    #[test]
    fn execucao_acompanha_quem_le() {
        assert_eq!(set_exec(0o640, true), 0o750);
        assert_eq!(set_exec(0o755, false), 0o644);
        assert_eq!(set_exec(0o200, true), 0o300);
        // Mudar o grupo de um executável preserva a execução dele.
        assert_eq!(with_bits(0o755, 3, bits_for("rw", bits(0o755, 3), false)), 0o775);
        assert_eq!(with_bits(0o755, 3, bits_for("none", bits(0o755, 3), false)), 0o705);
    }

    #[test]
    fn pastas() {
        assert_eq!(choice_of(0o7, true), "rw");
        assert_eq!(choice_of(0o5, true), "r");
        assert_eq!(choice_of(0o4, true), "custom");
        assert_eq!(with_bits(0o755, 0, bits_for("none", 5, true)), 0o750);
    }

    #[test]
    fn bits_especiais_aparecem_e_ficam() {
        assert_eq!(chmod_text(0o1777), "chmod 1777");
        assert_eq!(with_bits(0o1777, 0, bits_for("r", 7, true)), 0o1775);
        assert_eq!(rwx(0o6), "rw-");
    }

    #[test]
    fn estilo_terminal() {
        assert_eq!(ls_mode(0o100777), "-rwxrwxrwx");
        assert_eq!(ls_mode(0o100644), "-rw-r--r--");
        assert_eq!(ls_mode(0o040755), "drwxr-xr-x");
        assert_eq!(ls_mode(0o041777), "drwxrwxrwt");
        assert_eq!(ls_mode(0o041776), "drwxrwxrwT");
        assert_eq!(ls_mode(0o104755), "-rwsr-xr-x");
        assert_eq!(ls_mode(0o102645), "-rw-r-Sr-x");
        assert_eq!(ls_mode(0o120777), "lrwxrwxrwx");
        assert_eq!(ls_mode(0o010600), "prw-------");
        assert_eq!(octal_text(0o100644), "644");
        assert_eq!(octal_text(0o040700), "700");
        assert_eq!(octal_text(0o041777), "1777");
    }
}
