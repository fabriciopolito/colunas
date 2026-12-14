//! Comando para instalar o que falta (decodificador de áudio, pkexec, ssh...),
//! conforme o gerenciador de pacotes da distribuição.
//!
//! Só as famílias testadas ganham comando: apt (Debian, Ubuntu, Mint, Zorin,
//! Pop!_OS), pacman (Arch, Manjaro, CachyOS, EndeavourOS) e zypper (openSUSE
//! Tumbleweed e Leap, GeckoLinux). Em qualquer outra, `command` devolve `None`
//! e quem chama mostra um texto genérico: melhor genérico que errado.

use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    Apt,
    Pacman,
    Zypper,
}

/// O que está faltando.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    /// Plugins do GStreamer: base (ogg, vorbis, opus), good (saída de som,
    /// flac, mp3), ugly (asf/wma) e libav (decodificadores de WMA, AAC...).
    Audio,
    Pkexec,
    Ssh,
    /// Módulos de rede do GIO: sftp, smb, ftp e dav.
    Network,
    /// Gerenciador de compactação e o 7z.
    Archive,
}

/// Família pelo `ID` e `ID_LIKE` do os-release. O `ID` vem primeiro (Manjaro
/// e CachyOS nem sempre põem "arch" no `ID_LIKE`); o SLES fica de fora de
/// propósito: o `ID_LIKE` dele é só "suse" e os repositórios não têm os
/// pacotes ugly e libav.
pub fn family_from(id: Option<&str>, id_like: Option<&str>) -> Option<Family> {
    let by_name = |name: &str| match name {
        "debian" | "ubuntu" | "linuxmint" | "zorin" | "pop" => Some(Family::Apt),
        "arch" | "manjaro" | "cachyos" | "endeavouros" => Some(Family::Pacman),
        "opensuse" | "geckolinux" => Some(Family::Zypper),
        n if n.starts_with("opensuse-") => Some(Family::Zypper),
        _ => None,
    };
    let id = id.map(str::to_ascii_lowercase);
    if let Some(f) = id.as_deref().and_then(by_name) {
        return Some(f);
    }
    let like = id_like.map(str::to_ascii_lowercase).unwrap_or_default();
    like.split_whitespace().find_map(by_name)
}

/// Família deste sistema (lida uma vez).
pub fn family() -> Option<Family> {
    static FAMILY: OnceLock<Option<Family>> = OnceLock::new();
    *FAMILY.get_or_init(|| {
        let text = crate::sysinfo::os_release_text()?;
        let id = crate::sysinfo::os_release_value(&text, "ID");
        let like = crate::sysinfo::os_release_value(&text, "ID_LIKE");
        family_from(id.as_deref(), like.as_deref())
    })
}

fn packages(family: Family, need: Need) -> &'static str {
    use Family::*;
    use Need::*;
    match (family, need) {
        (Apt, Audio) => {
            "gstreamer1.0-plugins-base gstreamer1.0-plugins-good gstreamer1.0-plugins-ugly gstreamer1.0-libav"
        }
        (Pacman, Audio) => "gst-plugins-base gst-plugins-good gst-plugins-ugly gst-libav",
        (Zypper, Audio) => {
            "gstreamer-plugins-base gstreamer-plugins-good gstreamer-plugins-ugly gstreamer-plugins-libav"
        }
        (Apt, Pkexec) => "pkexec",
        // No Arch o pkexec vem dentro do polkit.
        (Pacman, Pkexec) => "polkit",
        (Zypper, Pkexec) => "pkexec",
        (Apt, Ssh) => "openssh-client",
        (Pacman, Ssh) => "openssh",
        (Zypper, Ssh) => "openssh-clients",
        (Apt, Network) => "gvfs-backends",
        // smb fica no gvfs-smb; dav, no gvfs-dnssd.
        (Pacman, Network) => "gvfs gvfs-smb gvfs-dnssd",
        // smb fica num pacote à parte.
        (Zypper, Network) => "gvfs-backends gvfs-backend-samba",
        // p7zip-full: no Ubuntu 22.04 o pacote "7zip" não traz o comando 7z;
        // nas versões novas o p7zip-full já puxa o 7zip.
        (Apt, Archive) => "file-roller p7zip-full",
        (Pacman, Archive) => "file-roller 7zip",
        (Zypper, Archive) => "file-roller 7zip",
    }
}

pub fn command_for(family: Family, need: Need) -> String {
    let install = match family {
        Family::Apt => "sudo apt install",
        Family::Pacman => "sudo pacman -S",
        Family::Zypper => "sudo zypper install",
    };
    format!("{install} {}", packages(family, need))
}

/// Comando para este sistema, ou `None` numa distribuição não testada.
pub fn command(need: Need) -> Option<String> {
    family().map(|f| command_for(f, need))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL_NEEDS: [Need; 5] = [Need::Audio, Need::Pkexec, Need::Ssh, Need::Network, Need::Archive];

    #[test]
    fn familia_pelo_os_release() {
        // (ID, ID_LIKE) como vêm nas distribuições.
        let casos = [
            (Some("debian"), None, Some(Family::Apt)),
            (Some("ubuntu"), Some("debian"), Some(Family::Apt)),
            (Some("linuxmint"), Some("ubuntu debian"), Some(Family::Apt)),
            (Some("zorin"), Some("ubuntu"), Some(Family::Apt)),
            (Some("pop"), Some("ubuntu debian"), Some(Family::Apt)),
            (Some("kali"), Some("debian"), Some(Family::Apt)),
            (Some("arch"), None, Some(Family::Pacman)),
            (Some("manjaro"), Some("arch"), Some(Family::Pacman)),
            (Some("cachyos"), None, Some(Family::Pacman)),
            (Some("endeavouros"), Some("arch"), Some(Family::Pacman)),
            (Some("opensuse-tumbleweed"), Some("opensuse suse"), Some(Family::Zypper)),
            (Some("opensuse-leap"), Some("suse opensuse"), Some(Family::Zypper)),
            (Some("geckolinux"), None, Some(Family::Zypper)),
            (Some("ManJaro"), None, Some(Family::Pacman)),
            // Não testadas: mensagem genérica.
            (Some("sles"), Some("suse"), None),
            (Some("fedora"), None, None),
            (Some("void"), None, None),
            (None, None, None),
        ];
        for (id, like, esperado) in casos {
            assert_eq!(family_from(id, like), esperado, "{id:?} / {like:?}");
        }
    }

    #[test]
    fn comandos_por_familia() {
        assert_eq!(
            command_for(Family::Apt, Need::Audio),
            "sudo apt install gstreamer1.0-plugins-base gstreamer1.0-plugins-good \
             gstreamer1.0-plugins-ugly gstreamer1.0-libav"
        );
        assert_eq!(command_for(Family::Pacman, Need::Pkexec), "sudo pacman -S polkit");
        assert_eq!(
            command_for(Family::Zypper, Need::Network),
            "sudo zypper install gvfs-backends gvfs-backend-samba"
        );
        // Todo par tem pacote e nenhum nome tem caractere que estrague o
        // markup (<tt>...</tt>) nas mensagens de conexão.
        for f in [Family::Apt, Family::Pacman, Family::Zypper] {
            for n in ALL_NEEDS {
                let p = packages(f, n);
                assert!(!p.is_empty());
                assert!(p.chars().all(|c| c.is_ascii_alphanumeric() || " .-+".contains(c)), "{p}");
            }
        }
    }
}
