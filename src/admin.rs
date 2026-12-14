//! Modo administrador: quando uma operação falha por falta de permissão
//! (pastas do sistema, arquivos de outro usuário), o Colunas oferece
//! fazê-la como administrador.
//!
//! - A senha é pedida pela janela padrão do sistema (`pkexec`, o mesmo do
//!   "Abrir como administrador" do Nemo), uma vez só para todos os itens.
//! - Os caminhos vão como argumentos separados para um pequeno script fixo
//!   (`SCRIPT`), nunca colados dentro do comando: nomes com espaços, aspas
//!   ou `;` não são interpretados.
//! - Só para pastas locais. O que é feito como administrador entra no
//!   histórico, mas não no Desfazer.
//! - Mandar para a Lixeira não existe como administrador: a oferta, nesse
//!   caso, é excluir permanentemente, e a janela diz isso com todas as letras.

use std::path::PathBuf;

use gtk::prelude::*;
use gtk::{gio, glib};

use crate::{jobs, oplog, util};

/// Uma operação a refazer como administrador.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdminOp {
    /// Comando do `SCRIPT`: cp, cpf, mv, mvf, rename, ln, lnf, rm, mkdir, mkfile.
    pub op: &'static str,
    pub a: PathBuf,
    /// Destino (para rm, mkdir e mkfile, igual a `a`).
    pub b: PathBuf,
}

impl AdminOp {
    pub fn new(op: &'static str, a: PathBuf, b: PathBuf) -> Self {
        AdminOp { op, a, b }
    }
}

/// Por que o administrador está sendo oferecido (muda o texto da janela).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reason {
    /// A operação em si (copiar, mover, renomear...).
    Same,
    /// Ir para a Lixeira: como administrador, só excluindo de vez.
    TrashDenied,
}

/// Roda como administrador. Cada operação é uma trinca de argumentos
/// (comando, a, b); para cada uma que dá certo, escreve "OK <índice>".
/// Erros vão para a saída de erro e não param as outras. Os erros do
/// próprio script saem como "colunas:<código>:<nome>" e são traduzidos em
/// `error_message`.
///
/// Como root, o script faz só o que foi autorizado:
/// - Criar (cp, mv, rename, mkfile...) nunca escreve por cima de algo que
///   tenha aparecido no destino depois da pergunta, nem através de um
///   atalho deixado ali (o que poderia atingir qualquer arquivo do sistema).
/// - Substituir (cpf, mvf) troca o item do destino de uma vez, sem seguir
///   um atalho que esteja lá: faz o novo numa pasta provisória privada ao
///   lado (`mktemp -d`, só o root entra) e troca com `rename`. Se algo
///   falhar, o destino fica como estava.
const SCRIPT: &str = r#"
# Substituir "$b" por "$a" (copiando ou movendo: $1 = cp ou mv).
substituir() {
  d=${b%/*}; [ -n "$d" ] || d=/
  t=$(mktemp -d "$d/.colunas-adm.XXXXXX") || return 1
  if [ "$1" = cp ]; then cp -a -T -- "$a" "$t/x"; else mv -T -- "$a" "$t/x"; fi || { rm -rf -- "$t"; return 1; }
  if mv -f -T -- "$t/x" "$b"; then rmdir -- "$t"; return 0; fi
  # Não deu para trocar: o destino ficou como estava. Ao mover, devolve
  # o item à origem; se nem isso der, ele fica guardado na provisória.
  if [ "$1" = cp ]; then rm -rf -- "$t"
  elif mv -T -- "$t/x" "$a"; then rmdir -- "$t"
  else echo "colunas:guardado:$t/x" >&2; fi
  return 1
}
i=0
while [ "$#" -ge 3 ]; do
  op=$1; a=$2; b=$3; shift 3
  case "$op" in
    cp)
      if [ -e "$b" ] || [ -L "$b" ]; then echo "colunas:existe:${b##*/}" >&2; false
      else cp -a -T -- "$a" "$b"; fi ;;
    cpf) substituir cp ;;
    mv)
      # Pasta já começada por uma tentativa anterior (outro disco): completa e apaga a origem.
      if [ -d "$b" ] && [ ! -L "$b" ]; then cp -a -T -- "$a" "$b" && rm -rf -- "$a"
      elif [ -e "$b" ] || [ -L "$b" ]; then echo "colunas:existe:${b##*/}" >&2; false
      else mv -T -- "$a" "$b"; fi ;;
    mvf) substituir mv ;;
    rename)
      if [ -e "$b" ] || [ -L "$b" ]; then echo "colunas:existe:${b##*/}" >&2; false
      else mv -T -- "$a" "$b"; fi ;;
    ln) ln -s -T -- "$a" "$b" ;;
    lnf) ln -s -f -T -- "$a" "$b" ;;
    rm) rm -rf -- "$a" ;;
    mkdir) mkdir -- "$a" ;;
    mkfile)
      # Arquivo vazio; nunca por cima de um existente (set -C: noclobber).
      if [ -e "$a" ] || [ -L "$a" ]; then echo "colunas:existe:${a##*/}" >&2; false
      else (set -C; : > "$a"); fi ;;
    *) echo "colunas:desconhecida:$op" >&2; false ;;
  esac && echo "OK $i"
  i=$((i+1))
done
exit 0
"#;

/// Erro de permissão (o que justifica oferecer o administrador)?
pub fn is_denied(err: &glib::Error) -> bool {
    err.matches(gio::IOErrorEnum::PermissionDenied)
}

/// Pergunta se quer fazer como administrador e, se sim, faz (pela fila de
/// operações, com a senha pedida pelo sistema).
pub fn offer(parent: Option<gtk::Window>, kind: oplog::Kind, reason: Reason, ops: Vec<AdminOp>) {
    // Trava final: como administrador, nunca apagar, mover, renomear ou
    // substituir a raiz, as pastas principais do sistema, a pasta pessoal
    // ou um disco montado.
    let mounts = crate::location::current_mounts();
    let (ops, refused): (Vec<AdminOp>, Vec<AdminOp>) =
        ops.into_iter().partition(|op| !touches_protected(op, &|p| is_protected(p, &mounts)));
    if !refused.is_empty() {
        let names: Vec<String> = refused.iter().map(|op| op.a.display().to_string()).collect();
        util::show_error(
            parent.as_ref(),
            tr!("Operação recusada por segurança"),
            &tr!(
                "A raiz do sistema, as pastas principais do sistema, a pasta pessoal e discos montados \
                 não são movidos, renomeados, substituídos nem excluídos, nem como administrador:\n{}",
                names.join("\n")
            ),
        );
    }
    if ops.is_empty() {
        return;
    }
    if glib::find_program_in_path("pkexec").is_none() {
        util::show_error(
            parent.as_ref(),
            tr!("Sem permissão"),
            &match crate::install_hint::command(crate::install_hint::Need::Pkexec) {
                Some(cmd) => tr!("Para fazer como administrador, instale o pkexec:\n{}", cmd),
                None => tr!(
                    "Para fazer como administrador, instale o pkexec \
                     pelo gerenciador de pacotes do sistema."
                )
                .to_string(),
            },
        );
        return;
    }

    let first = ops[0].a.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let what = if ops.len() == 1 { format!("“{first}”") } else { trn!("{} item", "{} itens", ops.len()) };
    let folder = ops[0]
        .b
        .parent()
        .map(|p| util::friendly_dir_name(&gio::File::for_path(p)))
        .unwrap_or_default();
    let primary = match (kind, reason) {
        (_, Reason::TrashDenied) => tr!("Sem permissão para mandar {} para a Lixeira.", what),
        (oplog::Kind::Copy, _) => tr!("Sem permissão para copiar {} para “{}”.", what, folder),
        (oplog::Kind::Move, _) => tr!("Sem permissão para mover {} para “{}”.", what, folder),
        (oplog::Kind::Link, _) => tr!("Sem permissão para criar atalhos em “{}”.", folder),
        (oplog::Kind::Delete, _) => tr!("Sem permissão para excluir {}.", what),
        (oplog::Kind::Rename, _) => tr!("Sem permissão para renomear {}.", what),
        (oplog::Kind::NewFolder, _) => tr!("Sem permissão para criar uma pasta em “{}”.", folder),
        (oplog::Kind::NewFile, _) => tr!("Sem permissão para criar um arquivo em “{}”.", folder),
        _ => tr!("Sem permissão para {}.", what),
    };
    let mut secondary = String::from(tr!(
        "Este local pertence ao sistema ou a outro usuário. Você pode fazer a operação \
         como administrador: o sistema vai pedir a sua senha."
    ));
    let (button, destructive) = match (kind, reason) {
        (_, Reason::TrashDenied) => {
            secondary.push_str(tr!(
                "\n\nComo administrador não há Lixeira: os itens serão EXCLUÍDOS \
                 PERMANENTEMENTE e não poderão ser recuperados."
            ));
            (tr!("Excluir permanentemente como administrador…"), true)
        }
        (oplog::Kind::Delete, _) => {
            secondary.push_str(tr!("\n\nOs itens serão apagados de vez e não poderão ser recuperados."));
            (tr!("Excluir como administrador…"), true)
        }
        _ => (tr!("Fazer como administrador…"), false),
    };
    secondary.push_str(&tr!(
        "\n\nO que for feito como administrador não pode ser desfeito com Desfazer{}.",
        crate::keymap::hint("win.undo")
    ));

    let dialog = gtk::MessageDialog::new(
        util::live_parent(parent.as_ref()),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        gtk::MessageType::Warning,
        gtk::ButtonsType::None,
        &primary,
    );
    dialog.set_title(tr!("Sem permissão"));
    dialog.set_secondary_text(Some(&secondary));
    dialog.add_button(tr!("Cancelar"), gtk::ResponseType::Cancel);
    let ok = dialog.add_button(button, gtk::ResponseType::Accept);
    ok.style_context().add_class(if destructive { "destructive-action" } else { "suggested-action" });
    dialog.set_default_response(if destructive { gtk::ResponseType::Cancel } else { gtk::ResponseType::Accept });

    let pending = std::cell::RefCell::new(Some(ops));
    dialog.connect_response(move |d, response| {
        d.close();
        let Some(ops) = pending.borrow_mut().take() else { return };
        if response == gtk::ResponseType::Accept {
            let kind = if reason == Reason::TrashDenied { oplog::Kind::Delete } else { kind };
            run(parent.clone(), kind, ops);
        }
    });
    dialog.show();
}

fn is_protected(path: &std::path::Path, mounts: &[crate::location::MountPoint]) -> bool {
    crate::location::is_protected_file(&gio::File::for_path(path), mounts)
}

/// A operação tira do lugar (apaga, move, renomeia) ou substitui um item
/// protegido? `rm`, `mv`, `mvf` e `rename` levam a origem (`a`); `cpf`,
/// `mvf` e `lnf` substituem o destino (`b`). Copiar, criar atalho e criar
/// pasta ou arquivo novo não tiram nada do lugar.
fn touches_protected(op: &AdminOp, protected: &dyn Fn(&std::path::Path) -> bool) -> bool {
    let source = matches!(op.op, "rm" | "mv" | "mvf" | "rename") && protected(&op.a);
    let target = matches!(op.op, "cpf" | "mvf" | "lnf") && protected(&op.b);
    source || target
}

fn run(parent: Option<gtk::Window>, kind: oplog::Kind, ops: Vec<AdminOp>) {
    let n = ops.len();
    let verb = match kind {
        oplog::Kind::Copy => tr!("Copiando"),
        oplog::Kind::Move => tr!("Movendo"),
        oplog::Kind::Link => tr!("Criando atalhos para"),
        oplog::Kind::Delete => tr!("Excluindo"),
        oplog::Kind::Rename => tr!("Renomeando"),
        oplog::Kind::NewFolder | oplog::Kind::NewFile => tr!("Criando"),
        _ => tr!("Processando"),
    };
    let title = trn!("{} 1 item como administrador", "{} {} itens como administrador", n, verb, n);
    let queued = matches!(kind, oplog::Kind::Copy | oplog::Kind::Move);
    let p2 = parent.clone();
    jobs::submit_admin(
        parent,
        title,
        queued,
        kind,
        move |p, c| {
            *p.current.lock().unwrap() = tr!("Esperando a senha do administrador…").to_string();
            match execute(&ops) {
                Ok((done, errors)) => {
                    let mut results = p.results.lock().unwrap();
                    for i in done {
                        let op = &ops[i];
                        results.push((gio::File::for_path(&op.a), gio::File::for_path(&op.b)));
                    }
                    p.errors.lock().unwrap().extend(errors);
                }
                Err(Outcome::Dismissed) => c.cancel(),
                Err(Outcome::Failed(message)) => p.errors.lock().unwrap().push(message),
            }
        },
        move |progress| {
            let errors = std::mem::take(&mut *progress.errors.lock().unwrap());
            if !errors.is_empty() {
                util::show_error(p2.as_ref(), tr!("Nem tudo foi feito como administrador"), &errors.join("\n"));
            }
        },
    );
}

enum Outcome {
    /// A janela de senha foi fechada sem autorizar.
    Dismissed,
    Failed(String),
}

/// Roda o script com `pkexec` e devolve os índices que deram certo e as
/// mensagens de erro.
fn execute(ops: &[AdminOp]) -> Result<(Vec<usize>, Vec<String>), Outcome> {
    let mut cmd = std::process::Command::new("pkexec");
    cmd.arg("/bin/sh").arg("-c").arg(SCRIPT).arg("colunas");
    crate::i18n::prepare_command(&mut cmd);
    for op in ops {
        cmd.arg(op.op).arg(&op.a).arg(&op.b);
    }
    let out = cmd
        .output()
        .map_err(|e| Outcome::Failed(tr!("Não foi possível chamar o pkexec: {}", e)))?;
    match out.status.code() {
        Some(126) => return Err(Outcome::Dismissed),
        Some(127) => {
            return Err(Outcome::Failed(
                tr!("O administrador não autorizou (senha errada ou sem permissão para usar o pkexec).").to_string(),
            ))
        }
        _ => {}
    }
    let done = parse_ok(&String::from_utf8_lossy(&out.stdout));
    let stderr = String::from_utf8_lossy(&out.stderr);
    let mut errors: Vec<String> = stderr.lines().filter(|l| !l.trim().is_empty()).map(error_message).collect();
    if done.len() < ops.len() && errors.is_empty() {
        errors.push(tr!("Algumas operações não foram concluídas.").to_string());
    }
    Ok((done, errors))
}

/// Mensagem de erro do script no idioma escolhido.
fn error_message(line: &str) -> String {
    if let Some(name) = line.strip_prefix("colunas:existe:") {
        tr!("Já existe um item chamado “{}”.", name)
    } else if let Some(path) = line.strip_prefix("colunas:guardado:") {
        tr!("Não foi possível pôr o item no lugar; ele ficou guardado em “{}”.", path)
    } else if let Some(op) = line.strip_prefix("colunas:desconhecida:") {
        tr!("Operação desconhecida: {}", op)
    } else {
        line.to_string()
    }
}

fn parse_ok(stdout: &str) -> Vec<usize> {
    stdout.lines().filter_map(|l| l.strip_prefix("OK ")?.trim().parse().ok()).collect()
}

#[cfg(test)]
mod tests {
    /// Como administrador, nada que apague, mova ou substitua um item
    /// protegido; copiar dele ou criar ao lado continua valendo.
    #[test]
    fn administrador_nao_mexe_em_itens_protegidos() {
        use std::path::{Path, PathBuf};
        let protected = |p: &Path| p == Path::new("/usr") || p == Path::new("/media/u/PEN");
        let op = |o: &'static str, a: &str, b: &str| super::AdminOp::new(o, PathBuf::from(a), PathBuf::from(b));
        for blocked in [
            op("rm", "/usr", "/usr"),
            op("mv", "/media/u/PEN", "/home/u/PEN"),
            op("rename", "/usr", "/usr2"),
            op("mvf", "/usr", "/opt/usr"),
            op("cpf", "/home/u/usr", "/usr"),
            op("lnf", "/home/u/x", "/media/u/PEN"),
        ] {
            assert!(super::touches_protected(&blocked, &protected), "{blocked:?}");
        }
        for ok in [
            op("rm", "/usr/local/x", "/usr/local/x"),
            op("cp", "/usr", "/home/u/usr"),
            op("mkdir", "/usr", "/usr"),
            op("ln", "/media/u/PEN", "/home/u/atalho"),
            op("mv", "/etc/x.conf", "/etc/y.conf"),
        ] {
            assert!(!super::touches_protected(&ok, &protected), "{ok:?}");
        }
    }

    use super::*;

    /// Roda o script sem pkexec (como o próprio usuário), numa pasta
    /// temporária, para conferir cada comando.
    fn run_script(args: &[&str]) -> (Vec<usize>, String) {
        let out = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(SCRIPT)
            .arg("colunas")
            .args(args)
            .output()
            .unwrap();
        (parse_ok(&String::from_utf8_lossy(&out.stdout)), String::from_utf8_lossy(&out.stderr).to_string())
    }

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("colunas-teste-admin-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn s(p: &std::path::Path) -> String {
        p.to_string_lossy().to_string()
    }

    /// Nenhuma pasta provisória ".colunas-adm.*" sobrando.
    fn no_leftovers(dir: &std::path::Path) {
        let left: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(".colunas-adm."))
            .map(|e| e.file_name())
            .collect();
        assert!(left.is_empty(), "sobrou provisória: {left:?}");
    }

    /// A: criar (cp, mv) nunca escreve por cima de algo que apareceu no
    /// destino, nem através de um atalho deixado lá.
    #[test]
    fn create_never_overwrites_nor_follows_links() {
        let dir = temp("criar");
        std::fs::write(dir.join("a"), "novo").unwrap();
        std::fs::write(dir.join("alvo"), "protegido").unwrap();
        std::fs::write(dir.join("existente"), "antigo").unwrap();
        std::os::unix::fs::symlink(dir.join("alvo"), dir.join("atalho")).unwrap();
        let (a, ex, link) = (s(&dir.join("a")), s(&dir.join("existente")), s(&dir.join("atalho")));

        let (ok, err) = run_script(&["cp", &a, &ex, "cp", &a, &link, "mv", &a, &ex, "mv", &a, &link]);
        assert!(ok.is_empty(), "nada podia ter dado certo: {ok:?} {err}");
        assert_eq!(err.matches("colunas:existe:").count(), 4, "{err}");
        assert_eq!(std::fs::read_to_string(dir.join("alvo")).unwrap(), "protegido");
        assert_eq!(std::fs::read_to_string(dir.join("existente")).unwrap(), "antigo");
        assert!(dir.join("atalho").is_symlink());
        assert_eq!(std::fs::read_to_string(dir.join("a")).unwrap(), "novo", "a origem não pode sumir");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// O que já funcionava continua: copiar e mover para um nome livre, e
    /// completar um "mover" para outro disco que tinha parado no meio.
    #[test]
    fn create_still_works() {
        let dir = temp("criar-ok");
        std::fs::write(dir.join("a"), "a").unwrap();
        std::fs::create_dir_all(dir.join("Docs/sub")).unwrap();
        std::fs::write(dir.join("Docs/sub/resto.txt"), "resto").unwrap();
        // O "mover" anterior já tinha levado parte para o destino.
        std::fs::create_dir_all(dir.join("destino/Docs")).unwrap();
        std::fs::write(dir.join("destino/Docs/ja-movido.txt"), "j").unwrap();
        let p = |n: &str| s(&dir.join(n));
        let (ok, err) = run_script(&[
            "cp", &p("a"), &p("copia"),
            "mv", &p("a"), &p("movido"),
            "mv", &p("Docs"), &p("destino/Docs"),
        ]);
        assert_eq!(ok, vec![0, 1, 2], "{err}");
        assert_eq!(std::fs::read_to_string(dir.join("copia")).unwrap(), "a");
        assert_eq!(std::fs::read_to_string(dir.join("movido")).unwrap(), "a");
        assert!(!dir.join("a").exists());
        assert_eq!(std::fs::read_to_string(dir.join("destino/Docs/sub/resto.txt")).unwrap(), "resto");
        assert_eq!(std::fs::read_to_string(dir.join("destino/Docs/ja-movido.txt")).unwrap(), "j");
        assert!(!dir.join("Docs").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// B: Substituir troca o atalho do destino pelo arquivo, sem escrever no
    /// arquivo para onde ele aponta; e substitui arquivos comuns como antes,
    /// mantendo as permissões do novo.
    #[test]
    fn replace_swaps_links_instead_of_following_them() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp("substituir");
        std::fs::write(dir.join("alvo"), "protegido").unwrap();
        std::os::unix::fs::symlink(dir.join("alvo"), dir.join("atalho-cp")).unwrap();
        std::os::unix::fs::symlink(dir.join("alvo"), dir.join("atalho-mv")).unwrap();
        std::fs::write(dir.join("comum"), "antigo").unwrap();
        for (n, text) in [("novo-cp", "via cp"), ("novo-mv", "via mv"), ("novo-comum", "trocado")] {
            std::fs::write(dir.join(n), text).unwrap();
        }
        std::fs::set_permissions(dir.join("novo-comum"), std::fs::Permissions::from_mode(0o640)).unwrap();
        let p = |n: &str| s(&dir.join(n));
        let (ok, err) = run_script(&[
            "cpf", &p("novo-cp"), &p("atalho-cp"),
            "mvf", &p("novo-mv"), &p("atalho-mv"),
            "cpf", &p("novo-comum"), &p("comum"),
        ]);
        assert_eq!(ok, vec![0, 1, 2], "{err}");
        assert_eq!(std::fs::read_to_string(dir.join("alvo")).unwrap(), "protegido");
        for (n, text) in [("atalho-cp", "via cp"), ("atalho-mv", "via mv"), ("comum", "trocado")] {
            assert!(!dir.join(n).is_symlink(), "{n} devia ser um arquivo comum");
            assert_eq!(std::fs::read_to_string(dir.join(n)).unwrap(), text, "{n}");
        }
        assert!(dir.join("novo-cp").exists(), "copiar mantém a origem");
        assert!(!dir.join("novo-mv").exists(), "mover tira da origem");
        assert_eq!(std::fs::metadata(dir.join("comum")).unwrap().permissions().mode() & 0o777, 0o640);
        no_leftovers(&dir);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// B: se Substituir falhar, o destino fica como estava, a origem não se
    /// perde e não sobra provisória.
    #[test]
    fn failed_replace_keeps_everything() {
        let dir = temp("substituir-falha");
        std::fs::write(dir.join("destino"), "antigo").unwrap();
        std::fs::write(dir.join("novo"), "novo").unwrap();
        // O destino virou uma pasta (com algo dentro) depois da pergunta.
        std::fs::create_dir_all(dir.join("virou-pasta/dentro")).unwrap();
        let p = |n: &str| s(&dir.join(n));
        let (ok, err) = run_script(&[
            "cpf", &p("nao-existe"), &p("destino"),
            "mvf", &p("nao-existe"), &p("destino"),
            "cpf", &p("novo"), &p("virou-pasta"),
            "mvf", &p("novo"), &p("virou-pasta"),
        ]);
        assert!(ok.is_empty(), "{ok:?} {err}");
        assert_eq!(std::fs::read_to_string(dir.join("destino")).unwrap(), "antigo");
        assert!(dir.join("virou-pasta/dentro").is_dir());
        // Mover que não pôde trocar devolveu o item à origem.
        assert_eq!(std::fs::read_to_string(dir.join("novo")).unwrap(), "novo");
        assert!(!err.contains("colunas:guardado:"), "{err}");
        no_leftovers(&dir);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Nomes difíceis (espaço, ";", começando com "-", quebra de linha) em
    /// todos os comandos novos.
    #[test]
    fn tricky_names_in_new_commands() {
        let dir = temp("nomes");
        let weird = dir.join("-x; rm -rf \"$HOME\" 'y'\nz");
        std::fs::create_dir(&weird).unwrap();
        std::fs::write(weird.join("-a b\n.txt"), "novo").unwrap();
        std::fs::write(weird.join("-c d\n.txt"), "antigo").unwrap();
        std::fs::write(weird.join("-e f\n.txt"), "outro").unwrap();
        let p = |n: &str| s(&weird.join(n));
        let (ok, err) = run_script(&[
            "cpf", &p("-a b\n.txt"), &p("-c d\n.txt"),
            "cp", &p("-a b\n.txt"), &p("-nova\n"),
            "cp", &p("-a b\n.txt"), &p("-e f\n.txt"), // já existe: recusa
            "mvf", &p("-a b\n.txt"), &p("-e f\n.txt"),
        ]);
        assert_eq!(ok, vec![0, 1, 3], "{err}");
        assert_eq!(std::fs::read_to_string(weird.join("-c d\n.txt")).unwrap(), "novo");
        assert_eq!(std::fs::read_to_string(weird.join("-nova\n")).unwrap(), "novo");
        assert_eq!(std::fs::read_to_string(weird.join("-e f\n.txt")).unwrap(), "novo");
        assert!(!weird.join("-a b\n.txt").exists());
        no_leftovers(&weird);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn error_messages() {
        assert!(error_message("colunas:guardado:/opt/x/.colunas-adm.abc/x").contains("/opt/x/.colunas-adm.abc/x"));
        assert!(error_message("colunas:existe:nota.txt").contains("nota.txt"));
    }

    #[test]
    fn script_commands() {
        let dir = std::env::temp_dir().join(format!("colunas-teste-admin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("pasta")).unwrap();
        std::fs::write(dir.join("pasta/a.txt"), "a").unwrap();
        // Nome com espaço, aspas e ponto e vírgula: não pode ser interpretado.
        let tricky = dir.join("x; rm -rf \"$HOME\" 'y'.txt");
        std::fs::write(&tricky, "t").unwrap();
        let p = |n: &str| dir.join(n).to_string_lossy().to_string();
        let t = tricky.to_string_lossy().to_string();

        let (ok, err) = run_script(&[
            "cp", &p("pasta"), &p("copia"),
            "mv", &t, &p("movido.txt"),
            "mkdir", &p("nova"), &p("nova"),
            "rename", &p("copia/a.txt"), &p("copia/b.txt"),
            "rename", &p("pasta/a.txt"), &p("movido.txt"), // já existe: falha
            "ln", &p("pasta"), &p("atalho"),
            "rm", &p("nova"), &p("nova"),
            "mkfile", &p("vazio"), &p("vazio"),
            "mkfile", &p("movido.txt"), &p("movido.txt"), // já existe: falha, sem apagar
        ]);
        assert_eq!(ok, vec![0, 1, 2, 3, 5, 6, 7], "{err}");
        assert!(err.contains("colunas:existe:b.txt") || err.contains("colunas:existe:movido.txt"), "{err}");
        assert!(err.contains("colunas:existe:movido.txt"), "{err}");
        assert_eq!(std::fs::read(dir.join("vazio")).unwrap(), b"");
        assert_eq!(std::fs::read_to_string(dir.join("copia/b.txt")).unwrap(), "a");
        assert_eq!(std::fs::read_to_string(dir.join("movido.txt")).unwrap(), "t");
        assert!(!tricky.exists());
        assert!(dir.join("atalho").is_symlink());
        assert!(!dir.join("nova").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
