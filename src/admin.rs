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
const SCRIPT: &str = r#"
i=0
while [ "$#" -ge 3 ]; do
  op=$1; a=$2; b=$3; shift 3
  case "$op" in
    cp) cp -a -T -- "$a" "$b" ;;
    cpf) cp -a -T -f -- "$a" "$b" ;;
    mv)
      # Pasta já começada por uma tentativa anterior (outro disco): completa e apaga a origem.
      if [ -d "$b" ] && [ ! -L "$b" ]; then cp -a -T -- "$a" "$b" && rm -rf -- "$a"
      else mv -T -- "$a" "$b"; fi ;;
    mvf) mv -T -f -- "$a" "$b" ;;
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
    if ops.is_empty() {
        return;
    }
    if glib::find_program_in_path("pkexec").is_none() {
        util::show_error(
            parent.as_ref(),
            tr!("Sem permissão"),
            tr!("Para fazer como administrador, instale o pkexec:\nsudo apt install pkexec"),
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
    secondary.push_str(tr!("\n\nO que for feito como administrador não pode ser desfeito com Ctrl+Z."));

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
