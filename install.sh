#!/usr/bin/env bash
# Compila o Colunas em modo release, instala em ~/.local/bin e cria o atalho
# no menu. Não precisa de sudo.
set -euo pipefail

cd "$(dirname "$0")"

# Carrega o Rust instalado pelo rustup, se ainda não estiver no PATH.
if ! command -v cargo >/dev/null 2>&1 && [ -f "$HOME/.cargo/env" ]; then
    # shellcheck disable=SC1091
    . "$HOME/.cargo/env"
fi
if ! command -v cargo >/dev/null 2>&1; then
    echo "Erro: o Rust (cargo) não foi encontrado."
    echo "Instale com:  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh"
    exit 1
fi
if ! pkg-config --exists gtk+-3.0 2>/dev/null; then
    echo "Erro: faltam as bibliotecas de desenvolvimento do GTK3."
    echo "Instale com:  sudo apt install build-essential pkg-config libgtk-3-dev libgtksourceview-4-dev libgstreamer1.0-dev"
    exit 1
fi
if ! pkg-config --exists gtksourceview-4 2>/dev/null; then
    echo "Erro: falta a biblioteca de desenvolvimento do GtkSourceView 4 (cores no preview de código)."
    echo "Instale com:  sudo apt install libgtksourceview-4-dev"
    exit 1
fi
if ! pkg-config --exists gstreamer-1.0 2>/dev/null; then
    echo "Erro: falta a biblioteca de desenvolvimento do GStreamer (player de música no preview)."
    echo "Instale com:  sudo apt install libgstreamer1.0-dev"
    exit 1
fi

echo "==> Compilando (modo release)… isso pode levar alguns minutos na primeira vez."
# Sem COLUNAS_INSTALL_KIND: o programa se reconhece como compilado do código-fonte.
env -u COLUNAS_INSTALL_KIND cargo build --release

echo "==> Instalando o programa em ~/.local/bin/colunas"
install -Dm755 target/release/colunas "$HOME/.local/bin/colunas"

echo "==> Criando o atalho no menu"
mkdir -p "$HOME/.local/share/applications"
# Aspas só se o caminho tiver espaço: o xdg-mime não acha o programa
# com aspas e ignora o Colunas como gerenciador padrão de pastas se assim escolhido pelo usuário.
bin="$HOME/.local/bin/colunas"
case "$bin" in *" "*) bin="\"$bin\"" ;; esac
sed "s|^Exec=.*|Exec=$bin %U|" colunas.desktop \
    > "$HOME/.local/share/applications/colunas.desktop"
chmod 644 "$HOME/.local/share/applications/colunas.desktop"
if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$HOME/.local/share/applications" >/dev/null 2>&1 || true
fi

# Registro para a atualização automática (Ajuda → Verificar por
# atualizações): de qual repositório veio e para onde foi copiado.
data_dir="${XDG_DATA_HOME:-$HOME/.local/share}/colunas"
mkdir -p "$data_dir"
printf 'repo=%s\nbin=%s\n' "$(pwd -P)" "$HOME/.local/bin/colunas" > "$data_dir/instalacao-codigo-fonte"

echo
echo "Pronto! Procure por “Colunas” no menu"
echo "ou rode no terminal:  ~/.local/bin/colunas"
