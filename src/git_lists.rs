//! Listas do projeto Git para as janelas "Branches", "Histórico" e
//! "Remotos". Lidas no processo filho, com as mesmas regras do status (ver
//! `git.rs`: libgit2 sem rede, nada do repositório é executado, nada é
//! gravado), em texto simples que o principal confere linha a linha.

use std::path::Path;

use crate::git::{self, clean_text, escape, unescape, ChildError, MAX_AUTHOR, MAX_NAME, MAX_SUMMARY};

/// Branches locais e remotos, com o último commit de cada um.
pub const PART_BRANCHES: &str = "branches";
/// Histórico a partir do HEAD.
pub const PART_HISTORY: &str = "history";
/// Remotos configurados (URLs sem senhas nem tokens).
pub const PART_REMOTES: &str = "remotes";

/// Quantos itens listar, no máximo (o total vem à parte, para o aviso).
pub const MAX_LOCAL_BRANCHES: usize = 1000;
pub const MAX_REMOTE_BRANCHES: usize = 2000;
pub const MAX_COMMITS: usize = 500;
pub const MAX_REMOTES: usize = 100;
/// Contar além disso não vale o tempo (num repositório hostil).
const MAX_COUNT: u64 = 1_000_000;
/// Maior URL mostrada.
const MAX_URL: usize = 2048;
/// Mensagem de commit no histórico (na dica): menor que a do painel.
const MAX_HISTORY_MESSAGE: usize = 1000;
const MAX_HISTORY_LINES: usize = 15;
/// Maior saída aceita do filho, para qualquer lista.
pub const MAX_LIST_OUTPUT: usize = 9 * 1024 * 1024;

const BRANCHES_MAGIC: &str = "colunas-git-branches 1";
const HISTORY_MAGIC: &str = "colunas-git-history 1";
const REMOTES_MAGIC: &str = "colunas-git-remotes 1";

/// Campo no meio de uma linha: como [`escape`], e os espaços também viram
/// `\x20` (um nome com espaço não desalinha os campos seguintes).
fn escape_field(text: &str) -> String {
    escape(text.as_bytes()).replace(' ', "\\x20")
}

/// Texto para mostrar, a partir de bytes quaisquer.
fn lossy(bytes: &[u8], max: usize) -> String {
    clean_text(&String::from_utf8_lossy(bytes), max)
}

/// Tira senhas e tokens de uma URL de remoto, para mostrar ou copiar:
/// - `https://usuario:token@host/x` e `https://token@host/x` → `https://host/x`
///   (em HTTP o "usuário" muitas vezes é o próprio token), e sem `?…`;
/// - `ssh://git:senha@host/x` → `ssh://git@host/x` (no SSH o usuário fica);
/// - `git@host:x` (forma curta do SSH) não tem onde pôr senha: fica igual.
pub fn redact_url(url: &str) -> String {
    let url = clean_text(url.trim(), MAX_URL);
    let Some(sep) = url.find("://") else { return url };
    let scheme = url[..sep].to_ascii_lowercase();
    let rest = &url[sep + 3..];
    let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(auth_end);
    let ssh = matches!(scheme.as_str(), "ssh" | "git+ssh" | "ssh+git");
    let authority = match authority.rfind('@') {
        Some(at) => {
            let (user, host) = (&authority[..at], &authority[at + 1..]);
            if ssh {
                let user = user.split(':').next().unwrap_or("");
                if user.is_empty() {
                    host.to_string()
                } else {
                    format!("{user}@{host}")
                }
            } else {
                host.to_string()
            }
        }
        None => authority.to_string(),
    };
    let tail = if ssh || scheme == "file" { tail } else { tail.split(['?', '#']).next().unwrap_or("") };
    format!("{}://{authority}{tail}", &url[..sep])
}

// ----------------------------------------------------------------------
// Processo filho
// ----------------------------------------------------------------------

/// Branches locais e remotos:
///
/// ```text
/// colunas-git-branches 1
/// local <quantos há>
/// b <atual 0|1> <id|-> <data|-> <nome>      (até MAX_LOCAL_BRANCHES)
/// s <resumo do último commit>
/// u <branch de origem>                      (só se houver)
/// remote <quantos há>
/// b 0 <id|-> <data|-> <nome>                (até MAX_REMOTE_BRANCHES)
/// s <resumo>
/// end
/// ```
pub(crate) fn read_branches(root: &Path) -> Result<String, ChildError> {
    let repo = git::open(root)?;
    let mut out = format!("{BRANCHES_MAGIC}\n");
    for (kind, word, max) in [
        (git2::BranchType::Local, "local", MAX_LOCAL_BRANCHES),
        (git2::BranchType::Remote, "remote", MAX_REMOTE_BRANCHES),
    ] {
        let mut total = 0u64;
        let mut lines = String::new();
        let mut listed = 0usize;
        if let Ok(list) = repo.branches(Some(kind)) {
            for item in list {
                let Ok((branch, _)) = item else { continue };
                // "origin/HEAD" só aponta para outro branch.
                if branch.get().symbolic_target_bytes().is_some() {
                    continue;
                }
                let Ok(name) = branch.name_bytes() else { continue };
                let name = lossy(name, MAX_NAME);
                if name.is_empty() {
                    continue;
                }
                total += 1;
                if total >= MAX_COUNT {
                    break;
                }
                if listed == max {
                    continue;
                }
                listed += 1;
                let current = kind == git2::BranchType::Local && branch.is_head();
                // Um branch que aponta para um objeto que falta: sem commit.
                let commit = branch.get().peel_to_commit().ok();
                let (id, time, summary) = match &commit {
                    Some(c) => (
                        c.id().to_string(),
                        c.author().when().seconds().to_string(),
                        lossy(c.summary_bytes().unwrap_or(b""), MAX_SUMMARY),
                    ),
                    None => ("-".into(), "-".into(), String::new()),
                };
                lines.push_str(&format!("b {} {id} {time} {}\n", u8::from(current), escape_field(&name)));
                lines.push_str(&format!("s {}\n", escape(summary.as_bytes())));
                if kind == git2::BranchType::Local {
                    let upstream = branch.upstream().ok().and_then(|u| u.name_bytes().ok().map(|n| lossy(n, MAX_NAME)));
                    if let Some(up) = upstream.filter(|u| !u.is_empty()) {
                        lines.push_str(&format!("u {}\n", escape_field(&up)));
                    }
                }
            }
        }
        out.push_str(&format!("{word} {total}\n"));
        out.push_str(&lines);
    }
    out.push_str("end\n");
    Ok(out)
}

/// Histórico a partir do HEAD, do mais novo para o mais antigo, como o
/// `git log`: fila pela data do commit e, na mesma data (ex.: depois de um
/// rebase), pela ordem de chegada, então o filho vem antes do pai. Lê só os
/// [`MAX_COMMITS`] primeiros, sem percorrer o histórico inteiro.
///
/// ```text
/// colunas-git-history 1
/// c <id> <quantos pais> <data do autor>
/// a <autor>
/// s <resumo>
/// m <mensagem inteira>
/// more 0|1      (há mais commits que os listados)
/// error 0|1     (parou num commit que falta ou não abriu)
/// end
/// ```
pub(crate) fn read_history(root: &Path) -> Result<String, ChildError> {
    use std::cmp::Reverse;
    use std::collections::{BinaryHeap, HashMap, HashSet};
    let repo = git::open(root)?;
    let mut out = format!("{HISTORY_MAGIC}\n");
    let finish = |mut out: String, more: bool, error: bool| {
        out.push_str(&format!("more {}\nerror {}\nend\n", u8::from(more), u8::from(error)));
        Ok(out)
    };
    let head = match repo.head() {
        Ok(head) => head,
        // Sem commits ainda: histórico vazio, sem erro.
        Err(e) if e.code() == git2::ErrorCode::UnbornBranch => return finish(out, false, false),
        Err(_) => return finish(out, false, true),
    };
    let Ok(first) = head.peel_to_commit() else { return finish(out, false, true) };
    // Na fila vai a chave (data, ordem de chegada); o commit fica à parte.
    let mut queue = BinaryHeap::new();
    let mut waiting = HashMap::new();
    let mut seen = HashSet::new();
    let mut arrival = 0u64;
    let mut count = 0usize;
    seen.insert(first.id());
    queue.push((first.time().seconds(), Reverse(arrival)));
    waiting.insert(arrival, first);
    while let Some((_, Reverse(key))) = queue.pop() {
        let Some(commit) = waiting.remove(&key) else { break };
        if count == MAX_COMMITS {
            return finish(out, true, false);
        }
        count += 1;
        let author = commit.author();
        out.push_str(&format!("c {} {} {}\n", commit.id(), commit.parent_count(), author.when().seconds()));
        out.push_str(&format!("a {}\n", escape(lossy(author.name_bytes(), MAX_AUTHOR).as_bytes())));
        out.push_str(&format!("s {}\n", escape(lossy(commit.summary_bytes().unwrap_or(b""), MAX_SUMMARY).as_bytes())));
        let message = git::clean_message_within(
            &String::from_utf8_lossy(commit.message_bytes()),
            MAX_HISTORY_MESSAGE,
            MAX_HISTORY_LINES,
        );
        out.push_str(&format!("m {}\n", escape(message.as_bytes())));
        for id in commit.parent_ids() {
            if !seen.insert(id) {
                continue;
            }
            match repo.find_commit(id) {
                Ok(parent) => {
                    arrival += 1;
                    queue.push((parent.time().seconds(), Reverse(arrival)));
                    waiting.insert(arrival, parent);
                }
                // Clone raso: o pai não existe de propósito; não é erro.
                Err(_) if repo.is_shallow() => {}
                Err(_) => return finish(out, false, true),
            }
        }
    }
    finish(out, false, false)
}

/// Remotos configurados, com as URLs sem senhas nem tokens:
///
/// ```text
/// colunas-git-remotes 1
/// r <nome>
/// f <URL de busca>
/// p <URL de envio>     (só se for outra)
/// end
/// ```
pub(crate) fn read_remotes(root: &Path) -> Result<String, ChildError> {
    let repo = git::open(root)?;
    let mut out = format!("{REMOTES_MAGIC}\n");
    if let Ok(names) = repo.remotes() {
        for name in names.iter_bytes().take(MAX_REMOTES) {
            let shown = lossy(name, MAX_NAME);
            if shown.is_empty() {
                continue;
            }
            let remote = std::str::from_utf8(name).ok().and_then(|n| repo.find_remote(n).ok());
            let fetch = remote.as_ref().map(|r| redact_url(&String::from_utf8_lossy(r.url_bytes()))).unwrap_or_default();
            let push = remote
                .as_ref()
                .and_then(|r| r.pushurl_bytes().map(|u| redact_url(&String::from_utf8_lossy(u))))
                .filter(|p| !p.is_empty() && *p != fetch);
            out.push_str(&format!("r {}\n", escape_field(&shown)));
            out.push_str(&format!("f {}\n", escape(fetch.as_bytes())));
            if let Some(push) = push {
                out.push_str(&format!("p {}\n", escape(push.as_bytes())));
            }
        }
    }
    out.push_str("end\n");
    Ok(out)
}

// ----------------------------------------------------------------------
// Lado do Colunas: o que veio do filho, conferido
// ----------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchItem {
    pub name: String,
    /// O branch em que o projeto está.
    pub current: bool,
    /// Último commit (id inteiro), se existir.
    pub id: Option<String>,
    /// Data do autor do último commit.
    pub time: Option<i64>,
    pub summary: String,
    /// Branch de origem (só nos locais).
    pub upstream: Option<String>,
}

impl BranchItem {
    pub fn short_id(&self) -> Option<&str> {
        self.id.as_deref().map(|id| &id[..7])
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Branches {
    pub local: Vec<BranchItem>,
    pub local_total: u64,
    pub remote: Vec<BranchItem>,
    pub remote_total: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitItem {
    pub id: String,
    /// Mais de um pai: um merge.
    pub parents: u32,
    pub time: i64,
    pub author: String,
    pub summary: String,
    pub message: String,
}

impl CommitItem {
    pub fn short_id(&self) -> &str {
        &self.id[..7]
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct History {
    pub commits: Vec<CommitItem>,
    /// Há mais commits que os listados.
    pub more: bool,
    /// A leitura parou num commit que falta.
    pub error: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteItem {
    pub name: String,
    pub fetch_url: String,
    pub push_url: Option<String>,
}

/// O texto de uma linha: só o que vem depois de `prefix`.
fn field<'a>(line: Option<&'a str>, prefix: &str) -> Option<&'a str> {
    line?.strip_prefix(prefix)
}

/// Texto escapado, limpo e com tamanho limitado (o codificado tem até 16
/// bytes por caractere: 4 de UTF-8, cada um como "\xNN").
fn decode_text(text: &str, max: usize) -> Option<String> {
    if text.len() > max * 16 + 16 {
        return None;
    }
    Some(clean_text(&String::from_utf8_lossy(&unescape(text)?), max))
}

/// As linhas do texto do filho, depois de conferir a primeira e o tamanho.
fn body<'a>(data: &'a [u8], magic: &str) -> Option<std::str::Split<'a, char>> {
    if data.len() > MAX_LIST_OUTPUT {
        return None;
    }
    let text = std::str::from_utf8(data).ok()?;
    let mut lines = text.strip_suffix('\n')?.split('\n');
    (lines.next()? == magic).then_some(lines)
}

fn decode_time(text: &str) -> Option<Option<i64>> {
    match text {
        "-" => Some(None),
        t => Some(Some(t.parse().ok()?)),
    }
}

pub fn decode_branches(data: &[u8]) -> Option<Branches> {
    let mut lines = body(data, BRANCHES_MAGIC)?.peekable();
    let mut out = Branches::default();
    for (word, max) in [("local ", MAX_LOCAL_BRANCHES), ("remote ", MAX_REMOTE_BRANCHES)] {
        let local = word == "local ";
        let total: u64 = field(lines.next(), word)?.parse().ok()?;
        let mut items = Vec::new();
        while let Some(line) = lines.next_if(|l| l.starts_with("b ")) {
            let mut parts = line[2..].splitn(4, ' ');
            let current = match parts.next()? {
                "0" => false,
                "1" if local => true,
                _ => return None,
            };
            let id = match parts.next()? {
                "-" => None,
                id if git::hex_id(id) => Some(id.to_ascii_lowercase()),
                _ => return None,
            };
            let time = decode_time(parts.next()?)?;
            let name = git::decode_name(parts.next()?)?;
            let summary = decode_text(field(lines.next(), "s ")?, MAX_SUMMARY)?;
            let upstream = match lines.next_if(|l| l.starts_with("u ")) {
                Some(_) if !local => return None,
                Some(l) => Some(git::decode_name(&l[2..])?),
                None => None,
            };
            items.push(BranchItem { name, current, id, time, summary, upstream });
            if items.len() > max || items.len() as u64 > total {
                return None;
            }
        }
        if local {
            if items.iter().filter(|b| b.current).count() > 1 {
                return None;
            }
            (out.local, out.local_total) = (items, total);
        } else {
            (out.remote, out.remote_total) = (items, total);
        }
    }
    (lines.next()? == "end" && lines.next().is_none()).then_some(out)
}

pub fn decode_history(data: &[u8]) -> Option<History> {
    let mut lines = body(data, HISTORY_MAGIC)?.peekable();
    let mut out = History::default();
    while let Some(line) = lines.next_if(|l| l.starts_with("c ")) {
        let mut parts = line[2..].split(' ');
        let id = parts.next().filter(|id| git::hex_id(id))?.to_ascii_lowercase();
        let parents: u32 = parts.next()?.parse().ok()?;
        let time: i64 = parts.next()?.parse().ok()?;
        if parts.next().is_some() {
            return None;
        }
        let author = decode_text(field(lines.next(), "a ")?, MAX_AUTHOR)?;
        let summary = decode_text(field(lines.next(), "s ")?, MAX_SUMMARY)?;
        let message = field(lines.next(), "m ")?;
        if message.len() > (MAX_HISTORY_MESSAGE + MAX_HISTORY_LINES) * 16 + 16 {
            return None;
        }
        let message = git::clean_message_within(
            &String::from_utf8_lossy(&unescape(message)?),
            MAX_HISTORY_MESSAGE,
            MAX_HISTORY_LINES,
        );
        out.commits.push(CommitItem { id, parents, time, author, summary, message });
        if out.commits.len() > MAX_COMMITS {
            return None;
        }
    }
    let flag = |line: Option<&str>, prefix: &str| match field(line, prefix)? {
        "0" => Some(false),
        "1" => Some(true),
        _ => None,
    };
    out.more = flag(lines.next(), "more ")?;
    out.error = flag(lines.next(), "error ")?;
    (lines.next()? == "end" && lines.next().is_none()).then_some(out)
}

pub fn decode_remotes(data: &[u8]) -> Option<Vec<RemoteItem>> {
    let mut lines = body(data, REMOTES_MAGIC)?.peekable();
    let mut out = Vec::new();
    while let Some(line) = lines.next_if(|l| l.starts_with("r ")) {
        let name = git::decode_name(&line[2..])?;
        // A URL passa de novo pela limpeza: nada de senha, mesmo que o filho
        // tenha mandado.
        let fetch_url = redact_url(&decode_text(field(lines.next(), "f ")?, MAX_URL)?);
        let push_url = match lines.next_if(|l| l.starts_with("p ")) {
            Some(l) => Some(redact_url(&decode_text(&l[2..], MAX_URL)?)),
            None => None,
        };
        out.push(RemoteItem { name, fetch_url, push_url });
        if out.len() > MAX_REMOTES {
            return None;
        }
    }
    (lines.next()? == "end" && lines.next().is_none()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("colunas-git-lists-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sig(name: &str, time: i64) -> git2::Signature<'static> {
        git2::Signature::new(name, "x@example.com", &git2::Time::new(time, 0)).unwrap()
    }

    /// Commit em HEAD com os arquivos da pasta, na data dada.
    fn commit_at(repo: &git2::Repository, message: &str, time: i64) -> git2::Oid {
        let mut index = repo.index().unwrap();
        index.add_all(["*"], git2::IndexAddOption::DEFAULT, None).unwrap();
        index.write().unwrap();
        let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
        let parent = repo.head().ok().and_then(|h| h.peel_to_commit().ok());
        let parents: Vec<&git2::Commit> = parent.iter().collect();
        let s = sig("Teste", time);
        repo.commit(Some("HEAD"), &s, &s, message, &tree, &parents).unwrap()
    }

    fn branches_of(root: &Path) -> Branches {
        decode_branches(read_branches(root).unwrap().as_bytes()).expect("formato válido")
    }

    fn history_of(root: &Path) -> History {
        decode_history(read_history(root).unwrap().as_bytes()).expect("formato válido")
    }

    fn remotes_of(root: &Path) -> Vec<RemoteItem> {
        decode_remotes(read_remotes(root).unwrap().as_bytes()).expect("formato válido")
    }

    #[test]
    fn urls_sem_credenciais() {
        assert_eq!(redact_url("https://user:ghp_SECRET@github.com/a/b.git"), "https://github.com/a/b.git");
        assert_eq!(redact_url("https://ghp_SECRET@github.com/a/b.git"), "https://github.com/a/b.git");
        assert_eq!(redact_url("HTTPS://x-access-token:T@host:8443/r"), "HTTPS://host:8443/r");
        assert_eq!(redact_url("https://host/r.git?private_token=T#x"), "https://host/r.git");
        assert_eq!(redact_url("http://a@b@host/r"), "http://host/r");
        assert_eq!(redact_url("ssh://git:senha@host:22/r.git"), "ssh://git@host:22/r.git");
        assert_eq!(redact_url("ssh://git@host/r.git"), "ssh://git@host/r.git");
        assert_eq!(redact_url("git+ssh://:x@host/r"), "git+ssh://host/r");
        assert_eq!(redact_url("git@github.com:a/b.git"), "git@github.com:a/b.git");
        assert_eq!(redact_url("/home/u/repo.git"), "/home/u/repo.git");
        assert_eq!(redact_url("file:///srv/r.git"), "file:///srv/r.git");
        assert_eq!(redact_url("https://host/a\nb"), "https://host/a b");
        // Sem "@" na autoridade, mesmo com "@" no caminho: nada muda.
        assert_eq!(redact_url("https://host/u@x/r"), "https://host/u@x/r");
    }

    #[test]
    fn branches_locais_e_remotos() {
        let base = temp("branches");
        let repo = git2::Repository::init(&base).unwrap();
        fs::write(base.join("a"), "a").unwrap();
        let first = commit_at(&repo, "Primeiro", 1_700_000_000);
        let current = repo.head().unwrap().shorthand().unwrap().to_string();
        repo.branch("feature/x", &repo.find_commit(first).unwrap(), false).unwrap();
        fs::write(base.join("a"), "b").unwrap();
        let second = commit_at(&repo, "Segundo\n\ncorpo", 1_700_000_100);
        // Remotos: um branch e o "origin/HEAD" (simbólico, fica de fora).
        repo.reference("refs/remotes/origin/main", first, true, "t").unwrap();
        repo.reference_symbolic("refs/remotes/origin/HEAD", "refs/remotes/origin/main", true, "t").unwrap();
        let mut cfg = fs::read_to_string(base.join(".git/config")).unwrap();
        cfg.push_str(&format!(
            "[remote \"origin\"]\n\turl = https://u:senha@h/x.git\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n[branch \"{current}\"]\n\tremote = origin\n\tmerge = refs/heads/main\n"
        ));
        fs::write(base.join(".git/config"), cfg).unwrap();
        // Um branch apontando para um objeto que não existe.
        fs::write(base.join(".git/refs/heads/quebrado"), format!("{}\n", "1".repeat(40))).unwrap();

        let b = branches_of(&base);
        assert_eq!((b.local_total, b.remote_total), (3, 1));
        let by_name = |n: &str| b.local.iter().find(|i| i.name == n).unwrap().clone();
        let cur = by_name(&current);
        assert!(cur.current);
        assert_eq!(cur.id.as_deref(), Some(second.to_string().as_str()));
        assert_eq!(cur.time, Some(1_700_000_100));
        assert_eq!(cur.summary, "Segundo");
        assert_eq!(cur.upstream.as_deref(), Some("origin/main"));
        let feat = by_name("feature/x");
        assert!(!feat.current && feat.upstream.is_none());
        assert_eq!(feat.summary, "Primeiro");
        let broken = by_name("quebrado");
        assert_eq!((broken.id, broken.time, broken.summary.as_str()), (None, None, ""));
        assert_eq!(b.remote.len(), 1);
        assert_eq!(b.remote[0].name, "origin/main");
        assert!(!read_branches(&base).unwrap().contains("senha"));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn branches_vazio_e_fora() {
        let base = temp("branches-vazio");
        git2::Repository::init(&base).unwrap();
        assert_eq!(branches_of(&base), Branches::default());
        let fora = temp("branches-fora");
        assert!(read_branches(&fora).is_err());
        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&fora);
    }

    #[test]
    fn historico_em_ordem_com_merge() {
        let base = temp("historico");
        let repo = git2::Repository::init(&base).unwrap();
        fs::write(base.join("a"), "1").unwrap();
        let a = commit_at(&repo, "A", 1_000);
        // Dois lados: "lado" (data 2000) e o HEAD (data 3000), depois o merge.
        let s = sig("Outra Pessoa", 2_000);
        let tree = repo.find_commit(a).unwrap().tree().unwrap();
        let side = repo.commit(None, &s, &s, "Lado", &tree, &[&repo.find_commit(a).unwrap()]).unwrap();
        fs::write(base.join("a"), "2").unwrap();
        let b = commit_at(&repo, "B", 3_000);
        let m = sig("Teste", 4_000);
        let tree = repo.find_commit(b).unwrap().tree().unwrap();
        let parents = [&repo.find_commit(b).unwrap(), &repo.find_commit(side).unwrap()];
        repo.commit(Some("HEAD"), &m, &m, "Merge\x1b[31m do lado\n\ncorpo", &tree, &parents).unwrap();

        let h = history_of(&base);
        let got: Vec<(&str, u32, i64)> = h.commits.iter().map(|c| (c.summary.as_str(), c.parents, c.time)).collect();
        assert_eq!(got, vec![("Merge [31m do lado", 2, 4_000), ("B", 1, 3_000), ("Lado", 1, 2_000), ("A", 0, 1_000)]);
        assert_eq!(h.commits[2].author, "Outra Pessoa");
        assert_eq!(h.commits[0].message, "Merge [31m do lado\n\ncorpo");
        assert!(!h.more && !h.error);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn historico_com_limite_raso_e_quebrado() {
        let base = temp("historico-limite");
        let repo = git2::Repository::init(&base).unwrap();
        for i in 0..(MAX_COMMITS + 5) {
            fs::write(base.join("a"), i.to_string()).unwrap();
            commit_at(&repo, &format!("c{i}"), 1_000 + i as i64);
        }
        let h = history_of(&base);
        assert_eq!(h.commits.len(), MAX_COMMITS);
        assert!(h.more && !h.error);
        assert_eq!(h.commits[0].summary, format!("c{}", MAX_COMMITS + 4));

        // Pai que falta: lista o que deu e avisa.
        let quebrado = temp("historico-quebrado");
        let repo = git2::Repository::init(&quebrado).unwrap();
        fs::write(quebrado.join("a"), "1").unwrap();
        let first = commit_at(&repo, "um", 1_000);
        fs::write(quebrado.join("a"), "2").unwrap();
        commit_at(&repo, "dois", 2_000);
        let hex = first.to_string();
        fs::remove_file(quebrado.join(format!(".git/objects/{}/{}", &hex[..2], &hex[2..]))).unwrap();
        let h = history_of(&quebrado);
        assert_eq!(h.commits.len(), 1);
        assert!(h.error);
        // Raso: o mesmo pai faltando é de propósito.
        fs::write(quebrado.join(".git/shallow"), format!("{hex}\n")).unwrap();
        let h = history_of(&quebrado);
        assert_eq!((h.commits.len(), h.error), (1, false));

        // Sem commits.
        let vazio = temp("historico-vazio");
        git2::Repository::init(&vazio).unwrap();
        assert_eq!(history_of(&vazio), History::default());
        for dir in [base, quebrado, vazio] {
            let _ = fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn remotos_sem_senhas() {
        let base = temp("remotos");
        git2::Repository::init(&base).unwrap();
        assert_eq!(remotes_of(&base), vec![]);
        let mut cfg = fs::read_to_string(base.join(".git/config")).unwrap();
        cfg.push_str(
            "[remote \"origin\"]\n\turl = https://fulano:ghp_SEGREDO@github.com/a/b.git\n\tpushurl = ssh://git:senha@host/b.git\n\
             [remote \"espelho\"]\n\turl = git@host:a/b.git\n\tpushurl = git@host:a/b.git\n",
        );
        fs::write(base.join(".git/config"), cfg).unwrap();
        let raw = read_remotes(&base).unwrap();
        assert!(!raw.contains("SEGREDO") && !raw.contains("senha") && !raw.contains("fulano"), "{raw}");
        let r = remotes_of(&base);
        assert_eq!(
            r,
            vec![
                RemoteItem { name: "espelho".into(), fetch_url: "git@host:a/b.git".into(), push_url: None },
                RemoteItem {
                    name: "origin".into(),
                    fetch_url: "https://github.com/a/b.git".into(),
                    push_url: Some("ssh://git@host/b.git".into())
                },
            ]
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn saidas_fora_do_formato_sao_recusadas() {
        let id = "a".repeat(40);
        let branches = format!(
            "{BRANCHES_MAGIC}\nlocal 2\nb 1 {id} 100 main\ns Resumo\nu origin/main\nb 0 - - a\\x20b\ns \nremote 1\nb 0 {id} 5 origin/main\ns x\nend\n"
        );
        let b = decode_branches(branches.as_bytes()).unwrap();
        assert_eq!(b.local[1].name, "a b", "espaço escapado no nome");
        assert_eq!(b.local[0].short_id(), Some("aaaaaaa"));
        for bad in [
            branches.replace("local 2", "local 1"),
            branches.replace("b 0 - - a", "b 1 - - a"),
            branches.replace(&format!("b 0 {id} 5 origin"), &format!("b 1 {id} 5 origin")),
            branches.replace("s x\nend", "s x\nu y\nend"),
            branches.replace(" 100 ", " cem "),
            branches.replace(&format!("b 1 {id}"), "b 1 xyz"),
            branches.replace("s Resumo\n", ""),
            branches.replace("remote 1\n", ""),
            branches.replace("end\n", ""),
            branches.replace("end\n", "end\nmais\n"),
            branches.replace("main\ns Resumo", "ma\\x07in\ns Resumo"),
            branches.replace(BRANCHES_MAGIC, "colunas-git-branches 2"),
        ] {
            assert_eq!(decode_branches(bad.as_bytes()), None, "{bad:?}");
        }

        let history = format!("{HISTORY_MAGIC}\nc {id} 2 100\na Ana\ns Resumo\nm Resumo\\x0a\\x0acorpo\nmore 0\nerror 0\nend\n");
        let h = decode_history(history.as_bytes()).unwrap();
        assert_eq!(h.commits[0].message, "Resumo\n\ncorpo");
        for bad in [
            history.replace(" 2 100", " 2"),
            history.replace(" 2 100", " -1 100"),
            history.replace(" 2 100", " 2 100 7"),
            history.replace("a Ana\n", ""),
            history.replace("m Resumo", "x Resumo"),
            history.replace("more 0", "more 2"),
            history.replace("error 0\n", ""),
            history.replace(&format!("c {id}"), "c 123"),
            history.replace("a Ana", &format!("a {}", "x".repeat(MAX_AUTHOR * 16 + 17))),
        ] {
            assert_eq!(decode_history(bad.as_bytes()), None, "{bad:?}");
        }
        let many = format!(
            "{HISTORY_MAGIC}\n{}more 1\nerror 0\nend\n",
            format!("c {id} 1 1\na x\ns x\nm x\n").repeat(MAX_COMMITS + 1)
        );
        assert_eq!(decode_history(many.as_bytes()), None);

        // Senha que chegasse do filho ainda é tirada no principal.
        let remotes = format!("{REMOTES_MAGIC}\nr origin\nf https://u:T@h/x\np https://h/y\nend\n");
        let r = decode_remotes(remotes.as_bytes()).unwrap();
        assert_eq!(r[0].fetch_url, "https://h/x");
        for bad in [
            remotes.replace("f https://u:T@h/x\n", ""),
            remotes.replace("r origin", "r "),
            remotes.replace("end\n", "p z\nend\n"),
            remotes.replace(REMOTES_MAGIC, "colunas-git-remotes 9"),
        ] {
            assert_eq!(decode_remotes(bad.as_bytes()), None, "{bad:?}");
        }
        assert_eq!(decode_remotes(b"\xff"), None);
        assert_eq!(decode_branches(&vec![b'x'; MAX_LIST_OUTPUT + 1]), None);
    }
}
