//! Zoom da listagem: Ctrl+mais, Ctrl+menos, Ctrl+0 e Ctrl+roda do mouse.
//!
//! Um nível por visualização (Lista, Colunas, Ícones), o mesmo em todas as
//! pastas, abas e janelas. (No modo Colunas várias pastas aparecem juntas:
//! um nível por pasta deixaria colunas vizinhas com alturas diferentes.)
//! A Galeria não tem zoom. A busca usa o nível da Lista.
//!
//! Só o ícone (e a altura da linha) muda; o texto continua na fonte do tema.
//! Mudar o nível não lê a pasta de novo: só redesenha. Vários passos
//! seguidos (roda girada rápido, tecla repetida) viram uma mudança só,
//! aplicada quando os passos param.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::time::Duration;

use gtk::gdk;
use gtk::glib;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Kind {
    /// Lista (e resultados da busca).
    List,
    Columns,
    Icons,
}

/// Quem recebe o Ctrl+roda de uma visão.
pub type StepCallback = std::rc::Rc<dyn Fn(Step)>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    In,
    Out,
    Reset,
}

/// Tamanhos do ícone (px) na Lista e nas Colunas. O primeiro é o padrão.
const ROW_LEVELS: [i32; 4] = [16, 24, 32, 48];
/// Tamanhos do ícone (px) nos Ícones. 48 é o padrão; 64 a 128 dependem de
/// registrar tamanhos novos no GTK (se falhar, o máximo fica em 48).
const ICON_LEVELS: [i32; 5] = [32, 48, 64, 96, 128];

/// Espera depois do último passo antes de aplicar.
const SETTLE: Duration = Duration::from_millis(120);

/// Orçamento de pixels das miniaturas de uma visão (o mesmo de antes do
/// zoom: 2000 miniaturas de 64 px). Em níveis grandes, menos miniaturas.
const THUMB_PIXEL_BUDGET: i64 = 2000 * 64 * 64;

pub fn default_level(kind: Kind) -> i32 {
    match kind {
        Kind::List | Kind::Columns => ROW_LEVELS[0],
        Kind::Icons => 48,
    }
}

/// Níveis disponíveis de um tipo de visualização.
pub fn levels(kind: Kind) -> &'static [i32] {
    match kind {
        Kind::List | Kind::Columns => &ROW_LEVELS,
        Kind::Icons if big_icon_sizes_available() => &ICON_LEVELS,
        Kind::Icons => &ICON_LEVELS[..2],
    }
}

/// Próximo nível. Um valor fora da lista conta como o padrão.
pub fn step_level(levels: &[i32], default: i32, current: i32, step: Step) -> i32 {
    let index = levels
        .iter()
        .position(|&l| l == current)
        .or_else(|| levels.iter().position(|&l| l == default))
        .unwrap_or(0);
    match step {
        Step::Reset => default,
        Step::In => levels[(index + 1).min(levels.len() - 1)],
        Step::Out => levels[index.saturating_sub(1)],
    }
}

/// O passo muda o nível atual? (Senão o item do menu fica apagado.)
pub fn can_step(kind: Kind, step: Step) -> bool {
    let current = level(kind);
    step_level(levels(kind), default_level(kind), current, step) != current
}

/// Valor lido das preferências: só vale se for um dos níveis.
pub fn validate(levels: &[i32], default: i32, value: Option<i32>) -> i32 {
    value.filter(|v| levels.contains(v)).unwrap_or(default)
}

/// Lado da célula da imagem nos Ícones (a miniatura ocupa a célula toda;
/// o ícone do tema fica no meio, como antes: 48 numa célula de 64).
pub fn icon_cell(px: i32) -> i32 {
    px + 16
}

/// Largura de um item nos Ícones (e do texto embaixo dele).
pub fn icon_item_width(px: i32) -> i32 {
    (icon_cell(px) + 32).max(96)
}

/// Quantas miniaturas carregar, no máximo, com miniaturas de `size` px.
pub fn max_thumbnails(max: usize, size: i32) -> usize {
    let side = size.max(1) as i64;
    ((THUMB_PIXEL_BUDGET / (side * side)) as usize).clamp(1, max)
}

// ----------------------------------------------------------------------
// Estado (o mesmo para todas as janelas)
// ----------------------------------------------------------------------

type Listener = Box<dyn Fn(Kind) -> bool>;

thread_local! {
    static CURRENT: RefCell<Option<HashMap<Kind, i32>>> = const { RefCell::new(None) };
    static LISTENERS: RefCell<Vec<Listener>> = const { RefCell::new(Vec::new()) };
    /// Nível pedido e ainda não aplicado.
    static PENDING: Cell<Option<(Kind, i32)>> = const { Cell::new(None) };
    static TIMER: RefCell<Option<glib::SourceId>> = const { RefCell::new(None) };
    /// Rolagem suave (touchpad) acumulada até completar um passo.
    static WHEEL: Cell<f64> = const { Cell::new(0.0) };
    static BIG_SIZES: RefCell<Option<HashMap<i32, gtk::IconSize>>> = const { RefCell::new(None) };
}

fn with_current<R>(f: impl FnOnce(&mut HashMap<Kind, i32>) -> R) -> R {
    CURRENT.with(|c| {
        let mut c = c.borrow_mut();
        let map = c.get_or_insert_with(|| {
            let saved = crate::settings::load_zoom();
            [Kind::List, Kind::Columns, Kind::Icons]
                .into_iter()
                .map(|k| (k, validate(levels(k), default_level(k), saved(k))))
                .collect()
        });
        f(map)
    })
}

/// Nível atual (px do ícone).
pub fn level(kind: Kind) -> i32 {
    with_current(|m| m.get(&kind).copied().unwrap_or(default_level(kind)))
}

/// Avisa `f` quando um nível muda. `f` devolve `false` para sair da lista
/// (a visão foi fechada).
pub fn connect_changed(f: impl Fn(Kind) -> bool + 'static) {
    LISTENERS.with(|l| l.borrow_mut().push(Box::new(f)));
}

fn notify(kind: Kind) {
    // Tira a lista do lugar enquanto avisa (um aviso pode se inscrever de novo).
    let listeners = LISTENERS.with(|l| std::mem::take(&mut *l.borrow_mut()));
    let alive: Vec<Listener> = listeners.into_iter().filter(|f| f(kind)).collect();
    LISTENERS.with(|l| {
        let mut l = l.borrow_mut();
        let added = std::mem::take(&mut *l);
        *l = alive;
        l.extend(added);
    });
}

/// Pede um passo de zoom. Só é aplicado quando os passos param.
pub fn request(kind: Kind, step: Step) {
    let base = match PENDING.get() {
        Some((k, px)) if k == kind => px,
        Some(_) => {
            // Outro tipo esperando (trocou de visualização no meio): aplica já.
            commit();
            level(kind)
        }
        None => level(kind),
    };
    let target = step_level(levels(kind), default_level(kind), base, step);
    PENDING.set(Some((kind, target)));
    TIMER.with(|t| {
        if let Some(id) = t.borrow_mut().take() {
            id.remove();
        }
        *t.borrow_mut() = Some(glib::timeout_add_local_once(SETTLE, || {
            TIMER.with(|t| t.borrow_mut().take());
            commit();
        }));
    });
}

fn commit() {
    let Some((kind, px)) = PENDING.take() else { return };
    if level(kind) == px {
        return;
    }
    with_current(|m| m.insert(kind, px));
    crate::settings::save_zoom(kind, px);
    notify(kind);
}

/// Ctrl+roda: `None` se não é zoom (a roda rola normalmente); `Some(passo)`
/// se é (o evento deve parar aqui; o passo pode ainda não ter completado).
pub fn wheel_step(event: &gdk::EventScroll) -> Option<Option<Step>> {
    let mods = event.state()
        & (gdk::ModifierType::CONTROL_MASK
            | gdk::ModifierType::SHIFT_MASK
            | gdk::ModifierType::MOD1_MASK
            | gdk::ModifierType::SUPER_MASK);
    if mods != gdk::ModifierType::CONTROL_MASK {
        return None;
    }
    let step = match event.direction() {
        gdk::ScrollDirection::Up => Some(Step::In),
        gdk::ScrollDirection::Down => Some(Step::Out),
        gdk::ScrollDirection::Smooth => {
            let dy = event.delta().1;
            let mut acc = WHEEL.get();
            if acc * dy < 0.0 {
                acc = 0.0; // mudou de direção
            }
            acc += dy;
            if acc <= -1.0 {
                WHEEL.set(0.0);
                Some(Step::In)
            } else if acc >= 1.0 {
                WHEEL.set(0.0);
                Some(Step::Out)
            } else {
                WHEEL.set(acc);
                None
            }
        }
        _ => None,
    };
    Some(step)
}

// ----------------------------------------------------------------------
// Tamanhos de ícone do GTK
// ----------------------------------------------------------------------

/// O GTK3 só desenha ícones do tema nos tamanhos de `GtkIconSize`. Para 64,
/// 96 e 128 é preciso registrar tamanhos novos (função antiga do GTK3, mas
/// presente em todas as versões 3.x). Se algo falhar, não há níveis acima
/// de 48.
fn big_sizes() -> Option<HashMap<i32, gtk::IconSize>> {
    BIG_SIZES.with(|b| {
        let mut b = b.borrow_mut();
        let map = b.get_or_insert_with(|| {
            [64, 96, 128]
                .into_iter()
                .map(|px| register_icon_size(px).map(|size| (px, size)))
                .collect::<Option<HashMap<_, _>>>()
                .unwrap_or_default()
        });
        (!map.is_empty()).then(|| map.clone())
    })
}

fn big_icon_sizes_available() -> bool {
    big_sizes().is_some()
}

#[allow(deprecated)]
fn register_icon_size(px: i32) -> Option<gtk::IconSize> {
    use glib::translate::FromGlib;
    let name = std::ffi::CString::new(format!("colunas-{px}")).ok()?;
    // SAFETY: nome válido terminado em zero; o GTK copia o nome.
    let raw = unsafe { gtk::ffi::gtk_icon_size_register(name.as_ptr(), px, px) };
    if raw == gtk::ffi::GTK_ICON_SIZE_INVALID {
        return None;
    }
    let (mut w, mut h) = (0, 0);
    // SAFETY: tamanho recém-registrado e ponteiros para inteiros locais.
    let ok = unsafe { gtk::ffi::gtk_icon_size_lookup(raw, &mut w, &mut h) };
    if ok == glib::ffi::GFALSE || w != px || h != px {
        return None;
    }
    // SAFETY: valor devolvido pelo próprio GTK.
    Some(unsafe { gtk::IconSize::from_glib(raw) })
}

/// Valor da propriedade "stock-size" para ícones de `px` pixels.
pub fn stock_size(px: i32) -> u32 {
    use glib::translate::IntoGlib;
    let size = match px {
        16 => gtk::IconSize::Menu,
        24 => gtk::IconSize::LargeToolbar,
        32 => gtk::IconSize::Dnd,
        48 => gtk::IconSize::Dialog,
        _ => big_sizes().and_then(|m| m.get(&px).copied()).unwrap_or(gtk::IconSize::Dialog),
    };
    size.into_glib() as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passos_ficam_dentro_dos_limites() {
        let l = &ROW_LEVELS;
        assert_eq!(step_level(l, 16, 16, Step::Out), 16);
        assert_eq!(step_level(l, 16, 16, Step::In), 24);
        assert_eq!(step_level(l, 16, 48, Step::In), 48);
        assert_eq!(step_level(l, 16, 32, Step::Reset), 16);
        let i = &ICON_LEVELS;
        assert_eq!(step_level(i, 48, 48, Step::Out), 32);
        assert_eq!(step_level(i, 48, 32, Step::Out), 32);
        assert_eq!(step_level(i, 48, 128, Step::In), 128);
        // Sem os tamanhos grandes: para em 48.
        assert_eq!(step_level(&i[..2], 48, 48, Step::In), 48);
        // Valor estranho conta como o padrão.
        assert_eq!(step_level(l, 16, 20, Step::In), 24);
    }

    #[test]
    fn passo_sem_efeito_nos_limites() {
        let l = &ROW_LEVELS;
        let muda = |cur, step| step_level(l, 16, cur, step) != cur;
        assert!(!muda(16, Step::Out), "menor nível: Reduzir apagado");
        assert!(!muda(16, Step::Reset), "já no normal: Tamanho normal apagado");
        assert!(muda(16, Step::In));
        assert!(!muda(48, Step::In), "maior nível: Aumentar apagado");
        assert!(muda(48, Step::Reset));
    }

    #[test]
    fn valor_gravado_invalido_volta_ao_padrao() {
        assert_eq!(validate(&ROW_LEVELS, 16, Some(32)), 32);
        assert_eq!(validate(&ROW_LEVELS, 16, Some(33)), 16);
        assert_eq!(validate(&ROW_LEVELS, 16, Some(-5)), 16);
        assert_eq!(validate(&ROW_LEVELS, 16, None), 16);
        assert_eq!(validate(&ICON_LEVELS[..2], 48, Some(96)), 48);
    }

    #[test]
    fn padrao_igual_ao_de_antes() {
        // Sem zoom, Ícones como antes: célula de 64 e item de 96.
        assert_eq!(icon_cell(48), 64);
        assert_eq!(icon_item_width(48), 96);
        assert_eq!(icon_item_width(32), 96);
        // E o mesmo limite de miniaturas.
        assert_eq!(max_thumbnails(2000, 64), 2000);
        assert_eq!(max_thumbnails(2000, 16), 2000);
        assert_eq!(max_thumbnails(1000, 48), 1000);
        // Nível grande: menos miniaturas (memória).
        assert!(max_thumbnails(2000, 144) < 400);
    }
}
