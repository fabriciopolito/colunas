//! Geradores de miniatura do sistema (padrão freedesktop)
//! `*.thumbnailer` em `~/.local/share/thumbnailers` e
//! `/usr/share/thumbnailers` (e demais pastas de dados do sistema), cada um
//! com `TryExec`, `Exec` e `MimeType`. Nada aqui é de uma distro só: usamos
//! o gerador que estiver instalado para o tipo pedido; sem nenhum, nada
//! acontece.
//!
//! O gerador roda sem shell (argumentos montados do `Exec`), sem entrada e
//! sem saída, num grupo de processos próprio e com limite de tempo: passou
//! do limite, o grupo inteiro é encerrado.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use gtk::glib;

#[derive(Clone, Debug, PartialEq)]
pub struct Thumbnailer {
    exec: String,
}

/// Por quanto tempo a escolha do gerador vale antes de procurar de novo
/// (um gerador instalado com o Colunas aberto passa a valer sozinho).
const FIND_TTL: Duration = Duration::from_secs(60);

static FOUND: Mutex<Vec<(String, Instant, Option<Thumbnailer>)>> = Mutex::new(Vec::new());

/// Pastas onde procurar, da mais importante para a menos importante.
fn search_dirs() -> Vec<PathBuf> {
    std::iter::once(glib::user_data_dir())
        .chain(glib::system_data_dirs())
        .map(|d| d.join("thumbnailers"))
        .collect()
}

/// O gerador instalado para o tipo (guardado por um minuto).
pub fn find_for(mime: &str) -> Option<Thumbnailer> {
    let mut found = FOUND.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, when, t)) = found.iter().find(|(m, _, _)| m == mime) {
        if when.elapsed() < FIND_TTL {
            return t.clone();
        }
    }
    let t = find_in(&search_dirs(), mime);
    found.retain(|(m, _, _)| m != mime);
    found.push((mime.to_string(), Instant::now(), t.clone()));
    t
}

/// Procura nas pastas, em ordem. Um arquivo com o mesmo nome numa pasta
/// mais importante esconde o das outras (como no padrão). O programa do
/// `TryExec` (e o do `Exec`) precisa existir e ser executável.
fn find_in(dirs: &[PathBuf], mime: &str) -> Option<Thumbnailer> {
    const GROUP: &str = "Thumbnailer Entry";
    let mut seen = std::collections::HashSet::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else { continue };
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "thumbnailer"))
            .collect();
        files.sort();
        for file in files {
            let Some(name) = file.file_name().map(|n| n.to_os_string()) else { continue };
            if !seen.insert(name) {
                continue;
            }
            let kf = glib::KeyFile::new();
            if kf.load_from_file(&file, glib::KeyFileFlags::NONE).is_err() {
                continue;
            }
            let Ok(mimes) = kf.string_list(GROUP, "MimeType") else { continue };
            if !mimes.iter().any(|m| m.as_str() == mime) {
                continue;
            }
            if let Ok(try_exec) = kf.string(GROUP, "TryExec") {
                if glib::find_program_in_path(try_exec.as_str()).is_none() {
                    continue;
                }
            }
            let Ok(exec) = kf.string(GROUP, "Exec") else { continue };
            let program = glib::shell_parse_argv(exec.as_str()).ok().and_then(|a| a.into_iter().next());
            if program.and_then(glib::find_program_in_path).is_none() {
                continue;
            }
            return Some(Thumbnailer { exec: exec.to_string() });
        }
    }
    None
}

/// Monta os argumentos do `Exec`: %i (caminho), %u (endereço), %o (saída),
/// %s (tamanho), %% (%). Código desconhecido = gerador não é usado.
fn expand(exec: &str, input: &Path, uri: &str, output: &Path, size: i32) -> Option<Vec<OsString>> {
    let argv = glib::shell_parse_argv(exec).ok()?;
    if argv.is_empty() {
        return None;
    }
    argv.into_iter()
        .map(|arg| {
            let arg = arg.into_string().ok()?;
            let mut out = OsString::new();
            let mut chars = arg.chars();
            while let Some(c) = chars.next() {
                if c != '%' {
                    out.push(c.encode_utf8(&mut [0u8; 4]));
                    continue;
                }
                match chars.next()? {
                    'i' => out.push(input),
                    'u' => out.push(uri),
                    'o' => out.push(output),
                    's' => out.push(size.to_string()),
                    '%' => out.push("%"),
                    _ => return None,
                }
            }
            Some(out)
        })
        .collect()
}

impl Thumbnailer {
    /// Gera a miniatura de `input` em `output` (PNG de até `size` px).
    /// `true` só se o gerador terminou bem dentro do tempo.
    pub fn run(&self, input: &Path, uri: &str, output: &Path, size: i32, timeout: Duration) -> bool {
        match expand(&self.exec, input, uri, output, size) {
            Some(argv) => run_argv(&argv, timeout),
            None => false,
        }
    }
}

fn run_argv(argv: &[OsString], timeout: Duration) -> bool {
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    let Some((program, args)) = argv.split_first() else { return false };
    let child = std::process::Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn();
    let Ok(mut child) = child else { return false };
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if start.elapsed() < timeout => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                // Encerra o grupo todo (o gerador e o que ele abriu, como o
                // unsquashfs) antes de recolher o processo: até lá o número
                // do grupo não pode ser reaproveitado por outro programa.
                unsafe {
                    libc::kill(-(child.id() as i32), libc::SIGKILL);
                }
                let _ = child.wait();
                return false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn pasta(nome: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("colunas-teste-thumbnailer-{nome}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn script(dir: &Path, nome: &str, corpo: &str) -> PathBuf {
        let p = dir.join(nome);
        std::fs::write(&p, format!("#!/bin/sh\n{corpo}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    /// Argumentos montados sem shell: espaço, acento e aspas no caminho
    /// chegam inteiros; código desconhecido recusa o gerador.
    #[test]
    fn monta_argumentos() {
        let input = Path::new("/home/u/meu app ção 'x' $HOME.AppImage");
        let out = Path::new("/tmp/saída 1.png");
        let argv = expand("gerador -i %i -o %o -s %s --uri=%u 100%%", input, "file:///a%20b", out, 256).unwrap();
        let argv: Vec<String> = argv.into_iter().map(|a| a.into_string().unwrap()).collect();
        assert_eq!(
            argv,
            [
                "gerador",
                "-i",
                "/home/u/meu app ção 'x' $HOME.AppImage",
                "-o",
                "/tmp/saída 1.png",
                "-s",
                "256",
                "--uri=file:///a%20b",
                "100%"
            ]
        );
        assert!(expand("gerador %x", input, "", out, 1).is_none());
        assert!(expand("", input, "", out, 1).is_none());
        assert!(expand("gerador 'aberto", input, "", out, 1).is_none());
    }

    /// Escolha do gerador: pelo tipo, com TryExec existente, e a pasta mais
    /// importante esconde o arquivo de mesmo nome das outras.
    #[test]
    fn escolhe_gerador() {
        let user = pasta("user");
        let sys = pasta("sys");
        let entry = |dir: &Path, file: &str, try_exec: &str, exec: &str, mime: &str| {
            std::fs::write(
                dir.join(file),
                format!("[Thumbnailer Entry]\nTryExec={try_exec}\nExec={exec}\nMimeType={mime};\n"),
            )
            .unwrap();
        };
        let mime = "application/vnd.appimage";
        // Programa que não existe: ignorado.
        entry(&sys, "a.thumbnailer", "/nao/existe/gerador", "/nao/existe/gerador %i %o", mime);
        assert_eq!(find_in(&[user.clone(), sys.clone()], mime), None);
        // Outro tipo: ignorado.
        entry(&sys, "b.thumbnailer", "sh", "sh -c true %i %o", "image/png");
        assert_eq!(find_in(&[user.clone(), sys.clone()], mime), None);
        // Válido.
        entry(&sys, "c.thumbnailer", "sh", "sh sistema %i %o", mime);
        assert_eq!(find_in(&[user.clone(), sys.clone()], mime).unwrap().exec, "sh sistema %i %o");
        // O do usuário, com o mesmo nome, esconde o do sistema.
        entry(&user, "c.thumbnailer", "sh", "sh usuario %i %o", mime);
        assert_eq!(find_in(&[user.clone(), sys.clone()], mime).unwrap().exec, "sh usuario %i %o");
        // Arquivo quebrado não atrapalha.
        std::fs::write(user.join("0.thumbnailer"), "lixo sem grupo").unwrap();
        assert!(find_in(&[user.clone(), sys.clone()], mime).is_some());
        let _ = std::fs::remove_dir_all(&user);
        let _ = std::fs::remove_dir_all(&sys);
    }

    /// Com o gerador de verdade do sistema (o que estiver instalado para
    /// AppImage). Manual: COLUNAS_TESTE_APPIMAGE=/caminho/app.AppImage
    /// cargo test gerador_real -- --ignored
    #[test]
    #[ignore]
    fn gerador_real() {
        let input = PathBuf::from(std::env::var("COLUNAS_TESTE_APPIMAGE").expect("defina COLUNAS_TESTE_APPIMAGE"));
        let t = find_for("application/vnd.appimage").expect("nenhum gerador de miniatura de AppImage instalado");
        let dir = pasta("real");
        let out = dir.join("ícone gerado.png");
        use gtk::prelude::FileExt;
        let uri = gtk::gio::File::for_path(&input).uri();
        let start = Instant::now();
        assert!(t.run(&input, &uri, &out, 256, Duration::from_secs(10)), "o gerador falhou");
        let (_, w, h) = gtk::gdk_pixbuf::Pixbuf::file_info(&out).expect("saída não é imagem");
        eprintln!("gerador: {:?}; {}x{} em {:?}", t.exec, w, h, start.elapsed());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Terminou bem, falhou, ou passou do tempo (gerador e filhos são
    /// encerrados, sem travar).
    #[test]
    fn roda_com_limite_de_tempo() {
        let dir = pasta("run");
        let ok = script(&dir, "ok", "cp \"$1\" \"$2\"");
        let falha = script(&dir, "falha", "exit 1");
        let lento = script(&dir, "lento", "sleep 30 & echo $! > \"$2\"; wait");
        let input = dir.join("entrada com espaço.png");
        std::fs::write(&input, b"x").unwrap();
        let out = dir.join("saída.png");

        let t = |p: &Path| Thumbnailer { exec: format!("'{}' %i %o", p.display()) };
        assert!(t(&ok).run(&input, "", &out, 256, Duration::from_secs(5)));
        assert_eq!(std::fs::read(&out).unwrap(), b"x");
        assert!(!t(&falha).run(&input, "", &out, 256, Duration::from_secs(5)));

        let start = Instant::now();
        assert!(!t(&lento).run(&input, "", &out, 256, Duration::from_millis(300)));
        assert!(start.elapsed() < Duration::from_secs(5));
        // O "sleep" aberto pelo gerador também foi encerrado.
        let pid: i32 = std::fs::read_to_string(&out).unwrap().trim().parse().unwrap();
        std::thread::sleep(Duration::from_millis(100));
        let vivo = unsafe { libc::kill(pid, 0) } == 0;
        assert!(!vivo, "o processo filho {pid} continuou rodando");

        // Programa que não existe: falha, sem pânico.
        let nada = Thumbnailer { exec: "/nao/existe %i %o".into() };
        assert!(!nada.run(&input, "", &out, 256, Duration::from_secs(1)));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
