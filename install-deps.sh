#!/bin/sh
# Instala todas as dependências do Colunas (https://github.com/fabriciopolito/colunas)
# e deixa o Rust + Cargo prontos para compilar.
#
# Política (preferi não mexer no seu Rust caso já instalado): se o usuário JÁ tiver qualquer instalação do Rust
# (rustup, rustc/cargo da distro, ~/.cargo ou ~/.rustup), o script NÃO a
# modifica: não instala toolchain, não troca o default, não atualiza.
# Só faz um diagnóstico (somente leitura) e informa as versões.
# O rustup só é instalado quando não há nenhum sinal de Rust na máquina.
#
# Distros suportadas (testei em máquinas virtuais no VirtualBox):
#   apt    -> Debian, Ubuntu, Zorin OS
#   pacman -> Manjaro, CachyOS
#   zypper -> GeckoLinux (openSUSE)
#
# Uso:  sh install-deps.sh [opção]
#       (rode como usuário normal; o script chama sudo quando precisa)
#
# Opções (só valem quando NÃO há Rust na máquina):
#   --instalar-rust   instala o Rust via rustup sem perguntar
#   --sem-rust        não instala o Rust e não pergunta
#   -h, --help        mostra esta ajuda
#   (nenhuma)         pergunta interativamente; sem terminal, NÃO instala

set -eu

uso() {
    sed -n '/^# Uso:/,/^$/s/^# \{0,1\}//p' "$0"
}

# ---------------------------------------------------------------------------
# Parâmetros
# ---------------------------------------------------------------------------
RUST_MODE=perguntar
[ "$#" -le 1 ] || { uso >&2; printf 'ERRO: informe no máximo uma opção.\n' >&2; exit 2; }
case "${1:-}" in
    "")              ;;
    --instalar-rust) RUST_MODE=instalar ;;
    --sem-rust)      RUST_MODE=pular ;;
    -h|--help)       uso; exit 0 ;;
    *)               uso >&2; printf 'ERRO: opção desconhecida: %s\n' "$1" >&2; exit 2 ;;
esac

# ---------------------------------------------------------------------------
# Utilitários
# ---------------------------------------------------------------------------
info() { printf '\033[1;34m==>\033[0m %s\n' "$*"; }
ok()   { printf '\033[1;32m ok\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33m !!\033[0m %s\n' "$*" >&2; }
die()  { printf '\033[1;31mERRO:\033[0m %s\n' "$*" >&2; exit 1; }

if [ "$(id -u)" -eq 0 ]; then
    SUDO=""
else
    command -v sudo >/dev/null 2>&1 || die "sudo não encontrado. Rode como root ou instale o sudo."
    SUDO="sudo"
fi

# Usuário que vai receber o Rust (nunca instala o rustup no root se veio de sudo)
if [ "$(id -u)" -eq 0 ] && [ -n "${SUDO_USER:-}" ] && [ "${SUDO_USER}" != "root" ]; then
    TARGET_USER="$SUDO_USER"
    warn "Rodando via sudo: variáveis como CARGO_HOME/RUSTUP_HOME de '$TARGET_USER' não são vistas."
    warn "Prefira rodar como usuário normal para a detecção do Rust ser exata."
else
    TARGET_USER="$(id -un)"
fi

run_as_user() {
    if [ "$(id -un)" = "$TARGET_USER" ]; then
        sh -c "$1"
    else
        sudo -u "$TARGET_USER" -H sh -c "$1"
    fi
}

# ---------------------------------------------------------------------------
# Detecção do Rust e decisão (feita no início, antes de qualquer instalação,
# para que a pergunta não apareça no meio do processo)
# ---------------------------------------------------------------------------
# Sonda SOMENTE LEITURA executada como $TARGET_USER.
#  - cd / : evita que um rust-toolchain.toml no diretório atual dispare
#           a auto-instalação de toolchain do rustup ao rodar "rustc --version".
#  - RUSTUP_AUTO_INSTALL=0 : idem, para rustup >= 1.28.
#  - Sai com 0 se encontrou QUALQUER sinal de Rust, 1 se não há nada.
# shellcheck disable=SC2016  # as variáveis expandem no shell do usuário
RUST_PROBE='
    cd /
    export RUSTUP_AUTO_INSTALL=0
    CH="${CARGO_HOME:-$HOME/.cargo}"
    RH="${RUSTUP_HOME:-$HOME/.rustup}"
    [ -d "$CH/bin" ] && PATH="$CH/bin:$PATH"
    found=1
    for c in rustup rustc cargo; do
        if p="$(command -v "$c" 2>/dev/null)"; then
            found=0
            v="$("$c" --version 2>/dev/null | head -n1)" || v=""
            echo "   $c: $p  ${v:-(não responde: sem toolchain padrão?)}"
        fi
    done
    for d in "$CH" "$RH"; do
        [ -e "$d" ] && { found=0; echo "   diretório existente: $d"; }
    done
    exit "$found"
'

info "Verificando se o usuário '$TARGET_USER' já tem Rust..."
if RUST_INFO="$(run_as_user "$RUST_PROBE")"; then
    RUST_EXISTS=1
    INSTALL_RUST=0
    if [ "$RUST_MODE" = instalar ]; then
        warn "--instalar-rust ignorado: já existe um Rust, e ele não será modificado."
    fi
else
    RUST_EXISTS=0
    case "$RUST_MODE" in
        instalar) INSTALL_RUST=1 ;;
        pular)    INSTALL_RUST=0 ;;
        perguntar)
            if [ -t 0 ]; then
                printf 'Nenhum Rust encontrado. Instalar Rust + Cargo via rustup para "%s"? [s/N] ' "$TARGET_USER"
                read -r resp || resp=""
                case "$resp" in
                    s|S|sim|Sim|SIM) INSTALL_RUST=1 ;;
                    *)               INSTALL_RUST=0 ;;
                esac
            else
                warn "Sem terminal para perguntar e sem --instalar-rust: o Rust NÃO será instalado."
                INSTALL_RUST=0
            fi
            ;;
    esac
fi

# ---------------------------------------------------------------------------
# Detecção da distribuição
# ---------------------------------------------------------------------------
[ -r /etc/os-release ] || die "/etc/os-release não encontrado; não foi possível detectar a distro."
# shellcheck disable=SC1091
. /etc/os-release

DISTRO_ID="${ID:-desconhecida}"
DISTRO_LIKE="${ID_LIKE:-}"
DISTRO_NAME="${PRETTY_NAME:-$DISTRO_ID}"

case "$DISTRO_ID" in
    debian|ubuntu|zorin|linuxmint|pop)   PM=apt ;;
    manjaro|cachyos|arch|endeavouros)    PM=pacman ;;
    geckolinux|opensuse*|sles|suse)      PM=zypper ;;
    *)
        case " $DISTRO_LIKE " in
            *" debian "*|*" ubuntu "*) PM=apt ;;
            *" arch "*)                PM=pacman ;;
            *" suse "*|*" opensuse "*) PM=zypper ;;
            *) die "Distro não suportada: $DISTRO_NAME (ID=$DISTRO_ID, ID_LIKE=$DISTRO_LIKE)" ;;
        esac
        ;;
esac

info "Distro detectada: $DISTRO_NAME  (gerenciador: $PM)"

# ---------------------------------------------------------------------------
# Funções de pacote por gerenciador
# ---------------------------------------------------------------------------
pkg_refresh() {
    case "$PM" in
        apt)
            export DEBIAN_FRONTEND=noninteractive
            # Ubuntu/Zorin: meld e afins ficam no "universe"
            if [ "$DISTRO_ID" = "ubuntu" ] || [ "$DISTRO_ID" = "zorin" ]; then
                if command -v add-apt-repository >/dev/null 2>&1; then
                    $SUDO add-apt-repository -y universe >/dev/null 2>&1 || true
                fi
            fi
            $SUDO apt-get update
            ;;
        pacman)
            # Arch não suporta atualização parcial: sincroniza e atualiza o sistema
            $SUDO pacman -Syu --noconfirm
            ;;
        zypper)
            $SUDO zypper --non-interactive --gpg-auto-import-keys refresh
            ;;
    esac
}

pkg_install() {
    case "$PM" in
        apt)    $SUDO env DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends "$@" ;;
        pacman) $SUDO pacman -S --needed --noconfirm "$@" ;;
        zypper) $SUDO zypper --non-interactive install --auto-agree-with-licenses "$@" ;;
    esac
}

# Imprime (um por linha) os pacotes da lista que NÃO estão instalados.
pkg_missing() {
    case "$PM" in
        apt)
            for p in "$@"; do
                # shellcheck disable=SC2016  # ${Status} é formato do dpkg-query
                dpkg-query -W -f='${Status}' "$p" 2>/dev/null \
                    | grep -q 'install ok installed' || echo "$p"
            done
            ;;
        pacman)
            pacman -T "$@" 2>/dev/null || true
            ;;
        zypper)
            for p in "$@"; do
                rpm -q --whatprovides "$p" >/dev/null 2>&1 || echo "$p"
            done
            ;;
    esac
}

# Verdadeiro se algum pacote da lista de alternativas já está instalado.
any_installed() {
    for p in $1; do
        [ -z "$(pkg_missing "$p")" ] && return 0
    done
    return 1
}

# Instala o primeiro pacote disponível de uma lista de alternativas (opcionais).
install_optional() {
    desc="$1"; alts="$2"
    if any_installed "$alts"; then
        ok "$desc (já instalado)"
        return 0
    fi
    for p in $alts; do
        if pkg_install "$p" >/dev/null 2>&1; then
            ok "$desc ($p)"
            return 0
        fi
    done
    warn "Não foi possível instalar $desc (tentei: $alts). O Colunas funciona sem ele."
    return 0
}

# ---------------------------------------------------------------------------
# Listas de pacotes
# ---------------------------------------------------------------------------
case "$PM" in
    apt)
        REQUIRED="build-essential pkg-config curl git ca-certificates \
                  libgtk-3-dev libgtksourceview-4-dev \
                  libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev"
        OPT_ARCHIVE="file-roller"
        OPT_7Z="p7zip-full 7zip"
        OPT_MELD="meld"
        OPT_VTE="libvte-2.91-0"
        ;;
    pacman)
        REQUIRED="base-devel pkgconf curl git ca-certificates \
                  gtk3 gtksourceview4 \
                  gstreamer gst-plugins-base"
        OPT_ARCHIVE="file-roller"
        OPT_7Z="7zip p7zip"
        OPT_MELD="meld"
        OPT_VTE="vte3"
        ;;
    zypper)
        REQUIRED="gcc gcc-c++ make pkg-config curl git ca-certificates \
                  gtk3-devel gtksourceview4-devel \
                  gstreamer-devel gstreamer-plugins-base-devel"
        OPT_ARCHIVE="file-roller"
        OPT_7Z="p7zip-full 7zip p7zip"
        OPT_MELD="meld"
        OPT_VTE="libvte-2_91-0"
        ;;
esac

# ---------------------------------------------------------------------------
# 1) Dependências do sistema (só mexe no sistema se faltar algo)
# ---------------------------------------------------------------------------
# shellcheck disable=SC2086  # separação de palavras intencional
MISSING_REQ="$(pkg_missing $REQUIRED | tr '\n' ' ')"
NEED_OPT=0
for alts in "$OPT_ARCHIVE" "$OPT_7Z" "$OPT_MELD" "$OPT_VTE"; do
    any_installed "$alts" || NEED_OPT=1
done

if [ -z "${MISSING_REQ% }" ] && [ "$NEED_OPT" -eq 0 ]; then
    ok "Todas as dependências do sistema já estão instaladas; nada a fazer."
else
    # No Arch/Manjaro/CachyOS, "pacman -Syu" atualiza o sistema inteiro,
    # inclusive os pacotes rust/rustup da distro. Isso contraria a política
    # de não mexer no Rust do usuário, então pedimos confirmação explícita.
    if [ "$PM" = pacman ]; then
        RUST_PKGS="$(pacman -Qq rust rustup rust-src 2>/dev/null | tr '\n' ' ' || true)"
        if [ -n "${RUST_PKGS% }" ]; then
            warn "O pacman precisa de 'pacman -Syu' (atualização completa do sistema),"
            warn "e isso também atualizaria estes pacotes do Rust: $RUST_PKGS"
            if [ -t 0 ]; then
                printf 'Continuar mesmo assim? [s/N] '
                read -r resp
                case "$resp" in
                    s|S|sim|SIM) ;;
                    *) die "Cancelado. Instale manualmente: ${MISSING_REQ:-(apenas opcionais)}" ;;
                esac
            else
                die "Sem terminal para confirmar. Instale manualmente: ${MISSING_REQ:-(apenas opcionais)}"
            fi
        fi
    fi

    info "Atualizando índices de pacotes..."
    pkg_refresh

    if [ -n "${MISSING_REQ% }" ]; then
        info "Instalando dependências obrigatórias: $MISSING_REQ"
        # shellcheck disable=SC2086
        pkg_install $MISSING_REQ
    fi
    ok "Dependências obrigatórias instaladas"

    info "Instalando dependências opcionais (extração de arquivos, Meld e terminal integrado)..."
    install_optional "file-roller"              "$OPT_ARCHIVE"
    install_optional "suporte a 7z/rar"         "$OPT_7Z"
    install_optional "meld (comparar arquivos)" "$OPT_MELD"
    install_optional "VTE (terminal integrado)" "$OPT_VTE"
fi

# ---------------------------------------------------------------------------
# 2) Conferência das bibliotecas via pkg-config
# ---------------------------------------------------------------------------
info "Conferindo bibliotecas com pkg-config..."
MISSING=""
for lib in gtk+-3.0 gtksourceview-4 gstreamer-1.0 gstreamer-base-1.0; do
    if pkg-config --exists "$lib"; then
        ok "$lib $(pkg-config --modversion "$lib")"
    else
        MISSING="$MISSING $lib"
    fi
done
[ -z "$MISSING" ] || die "Bibliotecas não encontradas pelo pkg-config:$MISSING"

# ---------------------------------------------------------------------------
# 3) Rust + Cargo (decisão tomada no início do script)
# ---------------------------------------------------------------------------
if [ "$RUST_EXISTS" -eq 1 ]; then
    ok "Instalação de Rust existente encontrada; NÃO será modificada:"
    printf '%s\n' "$RUST_INFO"

    # Avisos (sem ação) para os casos em que a instalação existente
    # não está pronta para compilar.
    case "$RUST_INFO" in
        *"cargo: "*) ;;
        *) warn "cargo não encontrado no PATH. Instale-o você mesmo (ex.: pacote 'cargo' da distro ou 'rustup')." ;;
    esac
    case "$RUST_INFO" in
        *"não responde"*)
            warn "Há rustup sem toolchain padrão. Se quiser, rode você mesmo: rustup default stable" ;;
    esac
    warn "Se o Colunas exigir um Rust mais novo, atualize por conta própria"
    warn "(rustup update  ou  o gerenciador de pacotes da distro)."
elif [ "$INSTALL_RUST" -eq 1 ]; then
    # Rechecagem: se algo criou um Rust entre o início e agora, não toca.
    if run_as_user "$RUST_PROBE" >/dev/null; then
        die "Um Rust apareceu durante a execução; abortando para não modificá-lo."
    fi
    info "Instalando Rust e Cargo via rustup para '$TARGET_USER'..."
    # shellcheck disable=SC2016
    run_as_user '
        set -e
        curl --proto "=https" --tlsv1.2 -sSf https://sh.rustup.rs \
            | sh -s -- -y --profile default --default-toolchain stable
        . "${CARGO_HOME:-$HOME/.cargo}/env"
        echo "   rustc: $(rustc --version)"
        echo "   cargo: $(cargo --version)"
    '
    ok "Rust instalado (o rustup adicionou o ~/.cargo/bin ao PATH nos arquivos de perfil do shell)"
else
    warn "Rust NÃO instalado. Para compilar o Colunas, instale depois com:"
    warn "  sh $0 --instalar-rust     (ou veja https://rustup.rs)"
fi

if [ "$RUST_EXISTS" -eq 0 ] && [ "$INSTALL_RUST" -eq 0 ]; then
    ok "Dependências do sistema prontas (Rust pendente)."
    exit 0
fi

ok "Tudo pronto!"
cat <<'EOF'

Próximos passos:
  source "$HOME/.cargo/env"        # só se o Rust acabou de ser instalado (ou abra um novo terminal)
  git clone https://github.com/fabriciopolito/colunas.git
  cd colunas
  cargo run                        # compilar e testar
  ./install.sh                     # instalar em ~/.local/bin

EOF
