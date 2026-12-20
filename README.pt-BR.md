![Colunas](colunas.png)

# Colunas - gerenciador de arquivos para Linux com navegação em colunas

> 🇺🇸 **Read in English: [README.md](README.md)**

**Quick Look** na barra de espaço · **editar textos** direto do preview, com segurança · **Prateleira** · **comparar e sincronizar pastas** · **diff de arquivos** · **projetos Git** (só leitura) · **renomear em lote** por exemplo · **achar duplicados** · **etiquetas coloridas** (as mesmas do Dolphin) · **fila de cópias** com pausa e limite de velocidade · **paleta de comandos** (Ctrl+P) · **terminal integrado** (F4) · **SMB/SFTP/FTP/WebDAV** · desfazer tudo com Ctrl+Z

**Colunas** é um gerenciador de arquivos para Linux, escrito em Rust com GTK3.
Ele usa a navegação em colunas (cada pasta que você abre aparece numa nova
coluna à direita) e respeita a aparência do sistema: tema, ícones e cores do Linux.

Além das colunas, ele tem visualizações em Ícones, Lista e Galeria, abas,
painel de pré-visualização (fotos, SVG, código com cores de sintaxe, músicas,
edição de arquivos de texto),
pré-visualização rápida com a barra de espaço, paleta de comandos,
renomear em lote, comparar e sincronizar pastas, Prateleira para juntar
arquivos, etiquetas coloridas, comprimir/extrair, terminal integrado e
desfazer/refazer.

## Vídeo de demonstração

https://github.com/user-attachments/assets/c6afb170-9e80-4163-92ca-23a64deaa2bc

## Capturas de tela

### Navegação em colunas
![Navegação em colunas](screenshots/0_navegacao.png)

### Menu de contexto
![Menu de contexto com abrir, renomear, comparar, copiar, prateleira e propriedades](screenshots/0_navegacao_menu_contexto.png)

### Terminal integrado
![Terminal integrado embaixo dos arquivos, aberto com “Abrir no terminal”](screenshots/30_terminal_integrado_inferior.png)

![Terminal integrado no lado direito da janela](screenshots/31_terminal_integrado_direita.png)

### Etiquetas
![Etiquetas](screenshots/20_etiquetas.png)

![Etiquetas](screenshots/21_etiquetas.png)

![Etiquetas](screenshots/22_etiquetas.png)

![Etiquetas](screenshots/23_etiquetas.png)

### Pré-visualização de código
![Pré-visualização de código com cores de sintaxe](screenshots/1_preview_code.png)

### Pré-visualização de textos
![Pré-visualização de textos](screenshots/2_preview_textos.png)

### Editar arquivos de texto
![Janela de edição aberta pelo lápis do painel de pré-visualização, com o aviso de alterações não salvas](screenshots/29_editar_arquivo.png)

### Pré-visualização de imagens
![Pré-visualização de imagens com dados da foto](screenshots/3_preview_imagens.png)

### Player de música
![Player de música no painel de pré-visualização](screenshots/4_preview_musica.png)

### Comparar pastas
![Comparar e sincronizar pastas](screenshots/5_comparar_pastas.png)

### Comparar arquivos (diff)
![Duplo clique num arquivo diferente na comparação de pastas abre o diff](screenshots/17_diff_1.png)

![Diff lado a lado com as diferenças destacadas](screenshots/17_diff_2.png)

### Projetos Git
![Painel do projeto Git com as alterações em grupos e as janelas de branches, histórico e remotos](screenshots/35_git_window.png)

![Duplo clique num arquivo alterado no painel Git compara com o último commit](screenshots/35_git_diff.png)

### Renomear em lote
![Renomear vários arquivos a partir de um exemplo](screenshots/6_renomear_em_lote.png)

### Paleta de comandos
![Paleta de comandos (Ctrl+P)](screenshots/7_paleta_comandos.png)

### Prateleira (área temporária)
![Prateleira para juntar arquivos de pastas diferentes](screenshots/8_prateleira_area_temporaria.png)

### Conectar a servidor remoto
![Conectar a servidor (SMB, SFTP, FTP, WebDAV)](screenshots/9_conectar_servidor_remoto.png)

![Conectar a servidor (SMB, SFTP, FTP, WebDAV)](screenshots/14_sftp.png)

### Busca com filtros avançados
![Busca na pasta atual e subpastas](screenshots/10_busca.png)

### Arquivos duplicados
![Achar arquivos duplicados nas pastas escolhidas](screenshots/15_duplicados.png)

### Operações de arquivo
![Fila de operações com pausa, reordenação e limite de velocidade](screenshots/11_operacoes_de_arquivos.png)

### Histórico de operações
![Histórico de operações concluídas, canceladas e com erro](screenshots/12_historico_de_operacoes.png)

### Janela de conflitos
![Escolher entre mesclar, substituir, manter ambos ou pular quando o item já existe](screenshots/13_janela_de_conflitos.png)

### Somas de verificação
![MD5, SHA-1 e SHA-256 na janela de propriedades, com campo para conferir o hash publicado](screenshots/19_somas_de_verificacao.png)

### Interface em inglês
![Interface em inglês com o menu de contexto](screenshots/16_interface_ingles1.png)

### Colunas em outras distribuições
Ubuntu 
![Ubuntu](screenshots/24_ubuntu.png)
![Ubuntu](screenshots/25_ubuntu.png)

Manjaro Xfce
![Manjaro XFCE](screenshots/26_manjaro.png)

Kubuntu KDE
![Kubuntu KDE](screenshots/27_kubuntu.png)
![Kubuntu KDE](screenshots/28_kubuntu.png)

CachyOS MATE
![CachyOS MATE, com o terminal integrado e duas abas de terminal](screenshots/32_CachyOS_Mate.png)

openSUSE KDE
![openSUSE KDE](screenshots/33_Opensuse_KDE.png)

Zorin OS
![Zorin OS, com o terminal integrado e duas abas de terminal](screenshots/34_ZorinOS.png)

## Como foi feito

Sempre senti falta, no Linux de um gerenciador de arquivos que fosse leve, respeitasse a identidade visual do ambiente gráfico e principalmente, oferecesse uma boa visualização em colunas, permitindo navegar por diferentes níveis de diretórios de forma rápida, intuitiva e sem perder de vista a estrutura das pastas. Também queria reunir recursos avançados de produtividade em um único lugar, sem a necessidade de instalar vários programas diferentes.

Foi dessa necessidade que nasceu o Colunas. Desde o início, minha proposta foi desenvolver um aplicativo realmente útil para o dia a dia: produtivo, intuitivo, rápido, confiável e integrado ao sistema. E claro que, o Finder do macOS foi uma das minhas principais inspirações.

Não queria criar apenas mais um aplicativo com uma aparência bonita, mas algo que transmitisse aquela sensação de que ele realmente pertence ao ambiente em que está sendo executado.

Por isso uma das decisões fundamentais do projeto foi seguir o tema GTK do sistema, permitindo que o Colunas assuma naturalmente a aparência de cada ambiente gráfico, em vez de impor uma identidade visual própria. Acredito que um bom aplicativo Linux não precisa chamar atenção pela aparência, mas pela qualidade da experiência que proporciona e pela forma como se integra ao restante do sistema.

Também faço questão de ser transparente sobre o processo de desenvolvimento: o Colunas é desenvolvido com assistência de inteligência artificial, principalmente do Claude. Nunca tive a intenção de esconder isso. Pelo contrário, considero a IA uma ferramenta importante no processo, que me permite dedicar mais tempo ao que considero essencial: avaliar decisões, testar funcionalidades, identificar problemas e aprimorar a experiência do usuário.

Antes de chegar a implementação atual, já havia desenhado algumas telas e iniciado o desenvolvimento por conta própria. No entanto, não consegui alcançar o resultado que imaginava naquele momento. A mudança para Rust, permitiu construir uma base muito mais adequada ao que eu queria para o projeto, tanto em termos de desempenho quanto de integração.

Ainda há muito trabalho pela frente: aprimorar o aplicativo, ampliar os testes em diferentes distribuições, preparar mais pacotes de instalação e melhorar a documentação, e isso faz parte da evolução do projeto.

## Requisitos

- Linux com GTK3. Feito e testado no **Linux Mint (Cinnamon)**, e roda
  também no Ubuntu, Kubuntu (KDE), Manjaro (Xfce), CachyOS (MATE), openSUSE
  (KDE) e Zorin OS (veja as capturas de tela acima). O script
  `install-deps.sh`, abaixo, instala as dependências nas distribuições que
  usam `apt`, `pacman` ou `zypper`.
- Rust (instalado pelo rustup).
- Bibliotecas de desenvolvimento do GTK3, GtkSourceView 4 e GStreamer.
- Para ver SVG como imagem: o carregador SVG do gdk-pixbuf (librsvg), que
  quase toda distro já traz (`librsvg2-common` no Debian/Ubuntu/Mint,
  `librsvg` no Arch/Manjaro, `gdk-pixbuf-loader-rsvg` no openSUSE). Sem ele,
  o SVG aparece como código, com um aviso.

## Instalação

### 1. Instalar as dependências (uma vez só)

Baixe o script `install-deps.sh` e rode-o como usuário normal (ele chama o
`sudo` quando precisa):

```bash
curl -fsSLO https://raw.githubusercontent.com/fabriciopolito/colunas/main/install-deps.sh
sh install-deps.sh
```

Sem `curl`? Use `wget https://raw.githubusercontent.com/fabriciopolito/colunas/main/install-deps.sh`. Se você já clonou o repositório, basta rodar
`sh install-deps.sh` dentro da pasta `colunas`. Vale ler o script antes de
rodar (`less install-deps.sh`).

O que o script faz por você:

- **Detecta a sua distribuição** e usa o gerenciador de pacotes dela: `apt`
  (Debian, Ubuntu, Linux Mint, Zorin OS, Pop!_OS), `pacman` (Arch, Manjaro,
  CachyOS, EndeavourOS) ou `zypper` (openSUSE, GeckoLinux). Em outra
  distribuição ele para e avisa, sem mudar nada.
- **Instala só o que falta**: compilador e ferramentas de compilação,
  `pkg-config`, `curl`, `git` e as bibliotecas de desenvolvimento do GTK3,
  GtkSourceView 4 e GStreamer. Se tudo já estiver lá, não muda nada.
- **Extras opcionais**: File Roller e suporte a 7z (para extrair 7z, rar e
  outros formatos), Meld (o botão **Abrir no Meld** ao comparar arquivos) e
  a biblioteca VTE (o terminal integrado; sem ela, “Abrir no terminal” abre
  o terminal do sistema). Se algum deles não puder ser instalado, ele só
  avisa: o Colunas funciona sem eles.
- **Nas distribuições baseadas em Arch** ele precisa rodar `pacman -Syu`, uma
  atualização completa do sistema (o Arch não aceita atualização parcial).
  Se isso também atualizaria pacotes do Rust da distribuição, ele pergunta
  antes.
- **Confere as bibliotecas** com o `pkg-config` e para com uma mensagem clara
  se alguma ainda estiver faltando.
- **Rust:** se você já tem qualquer instalação do Rust (rustup, `rustc`/`cargo`
  da distribuição, `~/.cargo` ou `~/.rustup`), ele **não mexe nela**: só
  mostra as versões encontradas. Se não houver Rust, ele pergunta se deve
  instalar Rust + Cargo pelo rustup (a resposta padrão é não). Para pular a
  pergunta, use `sh install-deps.sh --instalar-rust` (instala) ou
  `sh install-deps.sh --sem-rust` (não instala).

Se o Rust acabou de ser instalado, rode `source "$HOME/.cargo/env"` (ou abra
um terminal novo) antes de compilar.

### 2. Baixar o código

```bash
git clone https://github.com/fabriciopolito/colunas.git
cd colunas
```

### 3. Compilar e testar

```bash
cargo run
```

### 4. Instalar no menu

```bash
./install.sh
```

O script compila em modo release, instala o programa em `~/.local/bin/colunas`
e cria o atalho no menu (não precisa de `sudo`). Depois, procure
por **Colunas** no menu ou rode `~/.local/bin/colunas`.

Para atualizar, baixe a versão nova (`git pull`) e rode `./install.sh` de novo. Ou use **Ajuda → Verificar por atualizações → Atualizar agora**, que faz o mesmo (só com o repositório sem alterações locais) e depois oferece reiniciar o Colunas. O `install.sh` deixa um registro em `~/.local/share/colunas/` para isso: se você instalou com uma versão antiga do script, rode `./install.sh` uma vez.

### Desinstalar

```bash
rm ~/.local/bin/colunas ~/.local/share/applications/colunas.desktop
rm -r ~/.config/colunas        # opcional: apaga as preferências (e as cores das etiquetas)
rm -r ~/.local/share/colunas   # opcional: apaga o índice de etiquetas
```

As etiquetas continuam gravadas nos próprios arquivos (e o Dolphin continua
mostrando).

## Atalhos e comportamentos

### Navegação
| Ação | Como |
|---|---|
| Entrar numa pasta (Colunas) | Clique nela, ou seta → |
| Voltar para a coluna anterior | Seta ← |
| Abrir arquivo / entrar na pasta | Duplo clique, Ctrl+↓ ou Ctrl+O |
| Ir para a pasta pai | Ctrl+↑ |
| Voltar / Avançar | Alt+← / Alt+→ (ou Ctrl+[ / Ctrl+]) |
| Digitar um caminho | Ctrl+L (aceita `~/Documentos`) |
| Selecionar pelo nome | Digite as primeiras letras |
| Ícones / Lista / Colunas / Galeria | Ctrl+1 / Ctrl+2 / Ctrl+3 / Ctrl+4 (cada pasta lembra a sua) |
| Abrir/fechar pasta dentro da Lista | Clique no triângulo, ou setas → / ← |
| Abrir pasta numa aba nova | Clique do meio (nas listas, barra lateral e barra de caminho) ou menu de contexto |
| Conectar a servidor (Windows/SMB, SSH/SFTP, FTP, WebDAV) | Ctrl+K |
| Mostrar/ocultar arquivos ocultos | Ctrl+Shift+. ou Ctrl+H (os ocultos aparecem esmaecidos) |
| Ocultar / deixar de ocultar um item | Menu de contexto (usa o arquivo `.hidden`, igual ao Nemo) |
| Pasta pessoal / Documentos / Downloads / Área de trabalho | Ctrl+Shift+H / Ctrl+Shift+O / Ctrl+Alt+L / Ctrl+Shift+D |
| Ir para pasta | Ctrl+Shift+G (ou Ctrl+L) |
| Paleta de comandos: ir para qualquer pasta ou rodar um comando | Ctrl+P (Enter abre aqui, Ctrl+Enter numa aba nova) |

### Arquivos
| Ação | Como |
|---|---|
| Renomear | Enter (o nome fica selecionado sem a extensão) |
| Renomear vários de uma vez | Selecione os itens e aperte Enter |
| Comparar pastas | Selecione duas pastas › menu de contexto › Comparar pastas (ou “Comparar com…” numa só) |
| Mover para a lixeira | Delete ou Ctrl+Backspace (nunca apaga direto) |
| Copiar / Recortar / Colar | Ctrl+C / Ctrl+X / Ctrl+V (compatível com o Nemo) |
| Nova pasta | Ctrl+Shift+N |
| Nova pasta com os itens selecionados | Ctrl+Alt+N |
| Desfazer / Refazer | Ctrl+Z / Ctrl+Shift+Z (copiar, mover, renomear, lixeira, nova pasta, etiquetas) |
| Esvaziar a Lixeira | Ctrl+Shift+Delete (pede confirmação) |
| Colocar de volta (na Lixeira) | Botão na faixa da Lixeira ou menu de contexto |
| Duplicar | Ctrl+D (“nome cópia.txt”) |
| Propriedades | Ctrl+I |
| Menu de contexto | Botão direito (Abrir, Abrir com…, Renomear, Duplicar, Comprimir, Copiar, Recortar, Colar, Lixeira, Nova pasta, Abrir no terminal, Propriedades) |
| Pôr na Prateleira | Ctrl+Shift+B, menu de contexto, ou arraste para a Prateleira |
| Pôr/tirar etiqueta | Ctrl+Alt+1 a Ctrl+Alt+7 (as 7 primeiras etiquetas), bolinhas no menu de contexto, ou arraste para a etiqueta na barra lateral |
| Tirar todas as etiquetas | Ctrl+Alt+0 |
| Todas as etiquetas, criar uma nova | Menu de contexto › Etiquetas… |
| Arrastar e soltar | Move no mesmo disco, copia para outro disco. Segure Ctrl para copiar, Shift para mover, Ctrl+Shift para criar atalho |

### Janela de edição
| Ação | Como |
|---|---|
| Editar um arquivo de texto | Lápis (**Editar arquivo**) no canto de cima do texto, no painel de pré-visualização |
| Salvar | Ctrl+S |
| Buscar no arquivo | Ctrl+F (Enter / Shift+Enter ou Ctrl+G / Ctrl+Shift+G: próximo / anterior; Esc fecha a busca) |
| Desfazer / Refazer no texto | Ctrl+Z / Ctrl+Shift+Z (só o texto: não desfaz operações de arquivo) |

### Janela
| Ação | Como |
|---|---|
| Pré-visualização rápida | Espaço (as setas trocam o arquivo; Espaço ou Esc fecham) |
| Buscar na pasta atual e subpastas | Ctrl+F (Esc limpa) |
| Nova aba / fechar aba | Ctrl+T / Ctrl+W (clique do meio na aba também fecha) |
| Próxima / anterior aba | Ctrl+PageDown / Ctrl+PageUp |
| Nova janela | Ctrl+N |
| Painel de pré-visualização | Ctrl+Shift+P |
| Barra lateral / de caminho / de status | Ctrl+Alt+S / Ctrl+Alt+P / Ctrl+/ |
| Mostrar/esconder a Prateleira | Ctrl+Alt+B |
| Mostrar/esconder o terminal integrado | F4 ou Exibir › Terminal |

### Terminal integrado
| Ação | Como |
|---|---|
| Abrir o terminal numa pasta | Menu de contexto › Abrir no terminal (numa pasta ou na área vazia), paleta, ou F4 |
| Esconder / mostrar | F4 (dentro do terminal, só com o shell parado no prompt) ou o × do cabeçalho |
| Embaixo / à direita | Botão no cabeçalho do terminal (arraste a divisória para mudar o tamanho) |
| Nova aba / fechar aba | Ctrl+Shift+T / Ctrl+Shift+W (ou o × da aba) |
| Próxima / anterior aba | Ctrl+PageDown / Ctrl+PageUp |
| Copiar / Colar | Ctrl+Shift+C / Ctrl+Shift+V (ou botão direito) |
| Aumentar / diminuir / texto normal | Ctrl++ / Ctrl+− / Ctrl+0 |
| Inserir o caminho de um arquivo | Arraste o arquivo para o terminal |
| Abrir em janela separada | Botão no cabeçalho do terminal |

## Recursos

**Recentes** (barra lateral) mostra os arquivos usados ultimamente, os mais
novos primeiro. O painel de pré-visualização mostra os **dados das fotos**
(dimensões, câmera, lente, data, exposição, abertura, ISO, local) e o
**tamanho das pastas**; na Lista, o tamanho das pastas também é calculado
(desligue em ≡ › Exibir › Calcular tamanho das pastas).

Ao entrar numa pasta (Ícones, Lista e Galeria), o conteúdo novo **desliza**
da direita; ao voltar, da esquerda. O efeito segue a opção
“Ativar animações” das Preferências do Cinnamon.

**Paleta de comandos (Ctrl+P).** Digite parte do nome de uma pasta (“notas
fisc” acha `~/Documentos/Financeiro/2026/Notas fiscais`) ou de um comando
(“ocultos”, “nova aba”, “galeria”). As pastas que você mais usa e usou por
último aparecem primeiro; as outras pastas da pasta pessoal também são
encontradas, mesmo que você nunca as tenha aberto. Termos separados
precisam aparecer na ordem do caminho, e o último precisa estar no nome da
pasta. Começando com `/` ou `~`, oferece ir direto para o caminho digitado.

**Prateleira (Ctrl+Alt+B).** Uma bandeja à direita para juntar arquivos de
pastas diferentes enquanto navega. Arraste arquivos para ela (ou use
Ctrl+Shift+B); depois arraste-os para o destino, ou abra a pasta de destino e
clique em **Copiar aqui** ou **Mover aqui** (com itens selecionados na
Prateleira, só eles vão). Pôr ou tirar algo da Prateleira nunca mexe no
arquivo. Ela é a mesma em todas as janelas, continua lá depois de fechar o
Colunas e tira sozinha os itens que foram movidos ou apagados. Duplo clique
num item mostra ele na pasta; Delete tira da Prateleira.

**Renomear em lote.** Com vários itens selecionados, Enter abre a janela de
renomear: você renomeia o primeiro como exemplo e o Colunas deduz a regra
para os outros, mostrando todos os novos nomes antes de aplicar. Exemplos:
“IMG_4821” → “Praia_4821” troca “IMG” por “Praia” em todos; “IMG_4821” →
“Praia 01” numera 01, 02, 03…; “relatorio” → “2023 relatorio” põe “2023 ”
antes de cada nome. Em **Avançado** dá para escrever a regra com as marcas
`{nome}`, `{n}` (ou `{n:3}` para 001), `{num}` (o número que já está no
nome), `{data}` e `{hora}` (da foto, ou da modificação), `{camera}` e
`{pasta}`, e ordenar por nome ou por data. A extensão de cada arquivo é
mantida, conflitos aparecem com um aviso antes de aplicar, e um único
Ctrl+Z desfaz tudo.

**De onde veio o arquivo.** O painel de pré-visualização mostra a seção
**Origem**: o site de onde o arquivo foi baixado, o endereço e a página, e
com quais programas ele já foi aberto (quantas vezes e quando). O site é
gravado no arquivo pelo Chrome, Chromium, Brave e Edge (e pelo `wget --xattr`
e `curl --xattr`); o Firefox nem sempre grava. Em **Downloads**, a Lista
ganha a coluna **Origem**: clique no título dela para agrupar os downloads
por site.

**Pré-visualização de código.** Arquivos de texto aparecem no painel com
as cores de sintaxe do Editor de textos do Mint (Xed) — PHP, shell, Python,
Rust, JavaScript, HTML, CSS, JSON, SQL, Markdown e muitas outras — e com
números de linha. O esquema de cores é o mesmo escolhido no Xed (ou um
claro/escuro conforme o tema). O trecho ocupa o espaço livre do painel, e as
informações do arquivo ficam logo abaixo dele. Passando o mouse sobre o
texto, o painel se alarga suavemente até o texto ter 900 px de largura (se
a janela tiver espaço), e volta ao tamanho de antes quando o mouse sai.

**Pré-visualização de SVG.** Arquivos `.svg` e `.svgz` aparecem no painel
como imagem, sobre um fundo xadrez (desenhos transparentes não somem no tema
escuro), respeitando a proporção e na resolução da tela, inclusive em HiDPI.
Os botões **Imagem | Código** no topo do painel trocam para o código-fonte,
com as cores de sintaxe; a última escolha vale até fechar o Colunas. A
seção **Detalhes da imagem** mostra as dimensões. A pré-visualização rápida
(Espaço), a Galeria e as miniaturas também mostram o SVG desenhado, e a
miniatura é refeita quando o arquivo muda.

A segurança vem antes: o SVG é desenhado pelo librsvg num processo separado,
sem navegador nem JavaScript, e nada roda, é lido de outros arquivos ou é
buscado na rede. Antes de desenhar, o Colunas tira scripts, eventos (`on*`),
`foreignObject`, animações, folhas de estilo externas e qualquer referência
a outro arquivo ou endereço (ficam só imagens embutidas no próprio SVG);
entidades XML externas nunca são lidas. O desenho tem prazo de 5 segundos e
limite de memória, e para na hora quando você seleciona outro item. Se o SVG
for grande demais (mais de 8 MB), inválido, complexo demais (entidades que se
multiplicam, `<use>` em ciclo) ou demorar demais, o painel mostra o código
com um aviso discreto; quando algo foi retirado, o aviso diz “Partes ativas
ou externas do SVG foram ignoradas”.

**Editar arquivos de texto.** Arquivos de texto ganham um lápis
(**Editar arquivo**) no canto de cima do texto, no painel de
pré-visualização. Ele abre
o arquivo numa janela de edição própria; o painel e a pré-visualização
rápida continuam só para leitura. A janela tem **Salvar** (Ctrl+S),
**Salvar e manter cópia** (guarda o arquivo anterior como
“nome (original).txt”, depois “nome (original 2).txt”…, sem nunca
sobrescrever uma cópia), **Cancelar alteração** (volta ao conteúdo do
arquivo; Ctrl+Z desfaz) e **Buscar** (Ctrl+F, inclusive no que ainda não foi
salvo). Enquanto houver alteração, uma faixa avisa “Alterado, aguardando
salvamento” e o título ganha um “•”; os dois somem se o texto voltar a ser
igual ao arquivo. Fechar com alterações pergunta **Salvar / Descartar /
Voltar** (Esc também é Voltar), e o encerramento da sessão é adiado.

Na dúvida, o editor não abre. Ele só edita arquivos que pode salvar sem
estragar: formatos de texto conhecidos (txt, md, json, csv, xml, yaml,
código, scripts, configuração, legendas…), em UTF-8 (com ou sem BOM), sem
bytes nulos, com um tipo só de quebra de linha (LF ou CRLF), até 1 MiB, num
disco local (não em pastas de rede ou FUSE), com um nome só (sem link
simbólico nem hardlink), seus e de um grupo seu. Quando algo não bate, um
balão diz o motivo. Ao salvar, BOM, quebras de linha e a quebra no fim do
arquivo continuam como eram; JSON só é salvo se for válido (o erro mostra
linha e coluna); e se o arquivo mudou no disco depois de aberto, nada é
gravado (dá para copiar o seu texto ou recarregar o do disco). O texto é
gravado num arquivo temporário com as mesmas permissões, grupo, ACL e
etiquetas do original e trocado de uma vez: se algo falhar no meio, o
original fica intacto.

**Terminal integrado (F4).** “Abrir no terminal” abre um terminal dentro da
janela, embaixo dos arquivos ou à direita (o botão no cabeçalho troca o
lado; arraste a divisória para mudar o tamanho; lado e tamanho ficam
guardados), para rodar um comando rápido sem trocar de janela. É o mesmo
motor do GNOME Terminal (VTE), rodando o seu shell com a fonte e as cores do
perfil padrão do GNOME Terminal. Tem abas (Ctrl+Shift+T, Ctrl+Shift+W,
Ctrl+PageUp/PageDown), copiar e colar (Ctrl+Shift+C / Ctrl+Shift+V ou botão
direito), zoom do texto (Ctrl++ / Ctrl+− / Ctrl+0), e arrastar arquivos
para ele digita os caminhos. F4 esconde e mostra sem fechar os shells;
digitar `exit` fecha a aba.

Ele foi feito com cuidado. Com o foco no terminal, todas as teclas vão para
ele: Ctrl+Z, Ctrl+D ou Ctrl+W são do shell e nunca desfazem, duplicam ou
fecham nada no Colunas. Nada é digitado num shell por conta própria: “Abrir
no terminal” volta para uma aba que já está naquela pasta ou abre uma aba
nova nela. Os caminhos arrastados entram entre aspas, sem Enter, e só no
bash ou sh (nomes com quebra de linha ficam de fora). Fechar uma aba ou a
janela com um programa rodando pergunta antes. Se o terminal integrado não
conseguir abrir (sem a biblioteca VTE, shell inválido, sem PTY), o terminal
do sistema abre na mesma pasta.

**Músicas.** Arquivos MP3 (e outros formatos de áudio que o sistema toca)
ganham um player no painel: tocar/pausar, parar (volta ao início), linha do
tempo para avançar ou voltar e o tempo atual e total. A capa do álbum
aparece no lugar do ícone e a seção **Música** mostra título, artista,
álbum, ano e gênero. Com **Exibir › Tocar músicas ao selecionar** ligado,
a música começa sozinha ao selecionar o arquivo. Só uma toca por vez, e ela
para ao trocar de arquivo.

**Comprimir e extrair.** “Comprimir em…” (menu de contexto ou paleta)
pergunta o nome, o formato (.zip, .tar.gz, .tar.xz, .tar.bz2 ou .tar) e a
compressão (rápida, normal ou máxima); apertar Enter cria um .zip padrão,
com os nomes em UTF-8: acentos aparecem certos em qualquer sistema e
descompactador. Não precisa de nenhum programa externo e nunca substitui um
arquivo existente. “Extrair aqui” aparece
quando os itens selecionados são arquivos comprimidos: zip, tar, tar.gz
(tgz), tar.bz2, tar.xz, .gz, .bz2 e .xz são extraídos pelo próprio Colunas;
se o conteúdo for um item só, ele vai direto para a pasta, senão vai para
uma pasta com o nome do arquivo (nada é substituído: se o nome já existir,
ganha um número). Para 7z, rar e outros, o Colunas usa o Gerenciador de
compactação do Mint (File Roller, instalado pelo `install-deps.sh`). As duas
operações rodam em segundo plano, com barra de progresso e Cancelar, e
Ctrl+Z manda o resultado para a Lixeira.

**Ver o conteúdo de arquivos comprimidos.** No painel de pré-visualização e
no Quick Look, zip, tar, tar.gz, tar.bz2 e tar.xz ganham o botão “Ver
conteúdo”, que mostra as pastas e os arquivos de dentro (a escolha vale para
os próximos até fechar o Colunas). Antes de oferecer o botão, o arquivo é
conferido inteiro num processo separado, com limite de memória, de CPU e de
tempo: danificado, grande demais (.tar comprimido acima de 128 MB) ou com
mais de 20.000 itens, aparece um aviso no lugar do botão.

**Operações de arquivo.** Cópias, movimentos, compressões e extrações
aparecem juntas numa janela só (ela abre sozinha quando algo demora mais de
meio segundo, ou pela paleta: “Operações de arquivo”). Copiar, mover para
outro disco, comprimir e extrair entram numa **fila** e rodam uma de cada
vez, para não disputarem o disco; as que esperam podem subir ou descer na
fila. Ir para a Lixeira e mover dentro do mesmo disco não esperam. Cada
operação mostra a velocidade e quanto tempo falta, e pode ser **pausada**
(ela para no meio do arquivo e continua do mesmo ponto) ou cancelada. Embaixo
fica o **limite de velocidade** (1 a 100 MB/s), que é lembrado. Fechar a
janela não cancela nada: enquanto houver operações, um **círculo de
andamento** aparece na barra de ferramentas (ao lado dos botões de
visualização) e se enche conforme o progresso; um clique nele reabre a
janela, que também está no menu ≡ e na paleta. Na cópia entre pastas locais, o arquivo só ganha o
nome final quando está completo: cancelar nunca deixa um arquivo pela
metade, e as permissões, as datas e a origem do download são mantidas.

**Busca com filtros (Ctrl+F).** Ao entrar no campo Buscar, ele se alarga
e aparece uma barra no alto da pasta: à esquerda, onde a busca acontece; ao
lado, os botões **Tipo** (pasta, imagem, vídeo, música, documento, texto e
código, compactado), **Tamanho** (maior ou menor que um valor em KB, MB ou
GB; vale só para arquivos), **Modificado** (hoje, últimos 7 ou 30 dias,
este ano, há mais de 1 ano, ou entre duas datas) e **.\*** (nome como
expressão regular, ex.: `^IMG_\d+\.jpe?g$`; maiúsculas não fazem
diferença). Cada botão mostra o filtro escolhido em negrito. Com algum
filtro ligado, a busca funciona mesmo sem digitar nada: por exemplo, todos
os vídeos maiores que 1 GB. **Limpar** volta os filtros ao padrão; **✕**
(ou Esc) fecha a busca.

**Etiquetas coloridas.** Arquivos e pastas podem ter etiquetas, como
“Urgente” ou “Projeto X”, cada uma com uma cor. Elas aparecem como bolinhas
ao lado do nome, em todas as visualizações e nos resultados da busca.
Começam 7 etiquetas com nomes de cores (Vermelho, Laranja…), que você pode
renomear à vontade.

- **Pôr e tirar:** clique numa bolinha no fim do menu de contexto (passando
  o mouse aparece o nome e o atalho), use Ctrl+Alt+1 a 7, ou arraste os
  arquivos para a etiqueta na barra lateral. Com vários itens selecionados,
  a bolinha mostra ✓ se todos têm a etiqueta e – se só alguns têm.
- **Etiquetas…** (menu de contexto ou paleta) mostra todas as etiquetas com
  caixas de marcar; digite um nome novo e aperte Enter para criar uma
  etiqueta. O painel de pré-visualização e as Propriedades mostram as
  etiquetas do item, com o link **Editar…**.
- **Gerenciar etiquetas** (botão **Gerenciar…** na janela Etiquetas, “Todas
  as etiquetas…” na barra lateral ou paleta): criar, renomear, trocar a cor,
  mudar a ordem (ela define os atalhos Ctrl+Alt+1…7) e excluir. Renomear ou
  excluir muda também os arquivos que têm a etiqueta.
- **Barra lateral:** a seção **Etiquetas** lista todas; um clique mostra os
  arquivos com aquela etiqueta, de todas as pastas.
- Pôr e tirar etiquetas entra no Ctrl+Z.

As etiquetas ficam gravadas **no próprio arquivo**, no atributo estendido
`user.xdg.tags` (o padrão do freedesktop.org, o mesmo do Dolphin do KDE). Por
isso funcionam em qualquer distribuição, aparecem no Dolphin e vice-versa, e
acompanham o arquivo ao mover ou copiar pelo Colunas, com `cp -a` ou com
`rsync -X`. A cor e a ordem ficam em `~/.config/colunas/etiquetas.ini`.
Limites: pendrives FAT/exFAT, discos NTFS, servidores de rede e atalhos não
guardam etiquetas (a opção aparece desativada), e zip, Git e serviços de
nuvem não as levam junto. A lista da barra lateral vem de um índice que o
Colunas monta com as pastas que você abre e as buscas: um arquivo
etiquetado em outro programa numa pasta que você nunca abriu no Colunas só
aparece lá depois de abrir a pasta.

**Item já existe.** Ao copiar, mover ou criar atalho num lugar que já tem
um item com o mesmo nome, o Colunas pergunta item por item, mostrando o
existente e o novo lado a lado (tamanho, data e qual é o mais novo).
Arquivos: **Substituir**, **Substituir se mais antigo** (só troca se o
existente for mais antigo; senão, pula), **Manter ambos** (o novo ganha um
número no nome), **Pular** ou **Cancelar**. Pastas: **Mesclar** (junta o
conteúdo; itens repetidos lá dentro são perguntados de novo),
**Substituir** (a pasta existente vai para a Lixeira), Manter ambos, Pular
ou Cancelar. Marcando **Fazer o mesmo…**, a escolha vale para os próximos
arquivos (ou pastas) repetidos da mesma operação. Ao mover mesclando, o que
foi pulado continua na origem. Uma pasta mesclada não entra no Ctrl+Z
(desfazer levaria junto o que já estava lá).

**Modo administrador.** Quando copiar, mover, criar atalho, renomear,
criar pasta ou excluir falha por falta de permissão (pastas do sistema,
arquivos de outro usuário), o Colunas oferece **Fazer como
administrador…**: o sistema pede a senha uma vez (a mesma janela do “Abrir
como administrador” do Nemo) e todos os itens negados são feitos de uma
vez. Mandar para a Lixeira não existe como administrador: nesse caso a
oferta é **excluir permanentemente**, e a janela avisa. O que é feito como
administrador aparece no histórico, mas não pode ser desfeito com Ctrl+Z.
Só vale para pastas locais.

**Histórico de operações.** No menu ≡ (ou na paleta: “Histórico de
operações”) fica a lista do que já foi feito: copiar, mover, criar atalho,
Lixeira, colocar de volta, excluir, esvaziar a Lixeira, comprimir, extrair,
renomear (o renomear em lote vira uma linha só) e nova pasta. Cada linha
diz o que aconteceu (“foto.jpg” copiado para “Downloads”), quando, o
tamanho, quanto tempo levou e se foi cancelada ou teve erros. O botão de
pasta mostra o item onde ele está; o de aviso lista os erros. “Limpar
histórico” apaga só a lista, nunca os arquivos. São guardadas as 500
operações mais recentes.

**Comparar arquivos.** Com dois arquivos selecionados, menu de contexto ›
**Comparar arquivos** (com um só, **Comparar com…** pergunta qual é o
outro; também pela paleta). Os dois aparecem lado a lado, com as linhas
alinhadas e rolando juntas: removidas em vermelho, adicionadas em verde,
alteradas em azul, e dentro de uma linha alterada as palavras que mudaram
ficam mais fortes. Tem cores de sintaxe (as do Xed), números de linha,
próxima/anterior diferença (Alt+↓ / Alt+↑ ou F7 / Shift+F7) e **Ignorar
espaços em branco**. Na comparação de pastas, duplo clique num arquivo
diferente abre essa comparação. Arquivos binários (imagens, PDF…) ou
maiores que 20 MB não são mostrados: o Colunas só diz se são idênticos.
Para editar e juntar as mudanças, se o Meld estiver instalado
(`sudo apt install meld`), aparece o botão **Abrir no Meld**.

**Projetos Git.** Numa pasta que faz parte de um projeto Git, a barra de
caminho mostra à direita um selo com o branch atual. Clique nele (ou em
≡ › Exibir › Painel do projeto Git) para abrir o painel **Projeto Git**, ao
lado da Prateleira. Ele mostra o branch e o branch de origem (quantos
commits à frente ou atrás e quando foi a última busca no servidor), o
último commit (hash, mensagem, autor e data), um merge, rebase,
cherry-pick ou revert em andamento, com os arquivos em conflito, e os
arquivos alterados em três grupos: **Preparadas para o commit**, **Não
preparadas** e **Não rastreadas**. Duplo clique num arquivo alterado abre
a comparação com o último commit; num arquivo preparado, a do último
commit com a versão preparada. Os botões **Branches**, **Histórico** (os
500 commits mais recentes) e **Remotos** abrem janelas com as listas. Tudo
pode ser copiado: pelo botão de cada linha, por Ctrl+C na linha
selecionada ou por **Copiar tudo**. ⟳ lê o repositório de novo (F5 nas
janelas).

O painel **só lê**: não faz commit, não troca de branch e não busca nada no
servidor. Não precisa do programa `git`, porque a leitura vem embutida no
Colunas. Ela roda num processo separado, com limites de memória e tempo, e
nunca executa nada configurado no projeto (hooks, filtros). Senhas e tokens
das URLs não são mostrados. Por segurança, repositórios de outro usuário ou
com a pasta de trabalho em outro lugar não são lidos, e pastas em
servidores remotos não mostram o selo. A comparação do Git não oferece o
Meld: o lado do último commit é uma cópia temporária, apagada ao fechar a
janela.

**Achar duplicados.** Menu de contexto numa ou mais pastas › **Achar
duplicados…** (no fundo da pasta: “Achar duplicados nesta pasta…”; também
pela paleta). A procura compara só os arquivos que estão nas pastas de
**Procurar em**, no alto da janela: para achar a cópia de uma pasta que
está em outro lugar, use **+ Adicionar pasta…** (ou selecione as duas
pastas antes de abrir). Acha arquivos com conteúdo idêntico, byte a byte: primeiro
pelo tamanho, depois pelo começo e pelo fim de cada arquivo e, por último,
pelo conteúdo inteiro (SHA-256), com andamento e Cancelar. Links físicos
(o mesmo arquivo com dois nomes) não contam, porque apagar um não libera
espaço. Os grupos vêm ordenados pelo espaço que liberam. **Nada vem
marcado**: marque à mão as cópias que quer apagar ou escolha uma regra
(manter o mais antigo, o mais novo ou os que estão numa pasta) e clique em
**Aplicar**. Nunca dá para marcar todas as cópias de um grupo. Os marcados
vão para a **Lixeira**, depois de confirmar (e Ctrl+Z desfaz). Duplo clique
mostra a cópia na pasta; Espaço abre a pré-visualização rápida. Fotos
apenas parecidas (redimensionadas, salvas de novo) não são achadas.

**Comparar pastas.** Mostra lado a lado o que existe só numa pasta, o que é
diferente (e qual lado é mais novo) e, se quiser, o que é igual. Cada linha
sugere copiar para a direita (→) ou para a esquerda (←); clique na seta para
trocar ou para não fazer nada. **Sincronizar…** faz as cópias. Nada é
apagado: um arquivo que vai ser substituído vai antes para a Lixeira (se não
der, ele não é substituído).

As pastas se atualizam sozinhas quando algo muda. Nas Colunas, o caminho
selecionado fica em cinza e só a coluna ativa usa a cor de destaque. Na
barra lateral, passe o mouse num título para ocultar/mostrar a seção.

## Idioma

O Colunas está em 9 idiomas: **Português (Brasil)**, **English**,
**Español**, **Deutsch**, **Français**, **Italiano**, **Русский**,
**简体中文** (chinês simplificado) e **日本語**. Na primeira execução ele segue
o idioma do sistema, em qualquer variante regional (português de Portugal,
espanhol do México, alemão da Áustria...). Do chinês, só há o simplificado:
com o sistema em chinês tradicional (Taiwan, Hong Kong, Macau), em outro
idioma, ou se não der para saber, abre em inglês. O idioma é
lido das variáveis `LANGUAGE`, `LC_ALL`, `LC_MESSAGES` e `LANG` (nessa
ordem, como faz o gettext) e, se nenhuma disser o idioma, dos arquivos de
locale do sistema (`~/.config/locale.conf`, `/etc/locale.conf`,
`/etc/default/locale`, `/etc/sysconfig/i18n`, `/etc/env.d/02locale`,
`/etc/locale`).

Para trocar, use **Editar → Idioma** (**Edit → Language**). A troca vale na hora: as janelas
são refeitas no idioma novo, com as mesmas abas, e a escolha fica guardada.
Datas, horas, números e tamanhos também seguem o idioma ("21/11/2026 às
14:05" e "2,3 MB" em português, "Nov 21, 2026 at 2:05 PM" e "2.3 MB" em inglês), assim como os
textos do próprio GTK (seletor de arquivos, menus dos campos de texto), se o sistema tiver as traduções do GTK nesse idioma.

As traduções ficam em `po/`, um arquivo por idioma (formato gettext, embutidos
no programa na compilação). Um texto que falte num idioma aparece em inglês. No código, os textos passam por `tr!("…")` (ou `trn!` para
singular/plural, e `trc!("contexto", "…")` quando o mesmo texto precisa de
traduções diferentes, como “Voltar” = “Back” ou “Keep Editing”); o teste `cargo test todos_os_textos_tem_traducao` acusa
qualquer texto marcado que ainda não tenha tradução em algum dos idiomas.

## Configurações

O Colunas guarda em `~/.config/colunas/`:

- `colunas.ini` — tamanho da janela, barra lateral, visualização padrão,
  largura das colunas, painéis visíveis, arquivos ocultos, idioma, lado e
  tamanho do terminal integrado;
- `pastas.ini` — a visualização escolhida em cada pasta;
- `sessao.ini` — janelas e abas abertas (reabertas ao iniciar);
- `frequentes.tsv` — pastas que você abriu, quantas vezes e quando (paleta);
- `prateleira.txt` — itens da Prateleira;
- `historico.tsv` — histórico de operações (as 500 mais recentes).

Pode apagar qualquer um desses arquivos para voltar ao padrão.

## Desempenho

- Os resultados da busca entram em lotes (300 a cada 60 ms) e a ordenação fica
  suspensa até a busca terminar, então a janela continua respondendo enquanto você digita.
- A ordenação usa uma chave natural pré-calculada ("foto2" vem antes de "foto10").
- Miniaturas e tamanhos de pastas são aplicados em lotes, não um por um.
- Limite conhecido: nas visualizações Ícones e Galeria, pastas com cerca de
  10 mil itens ainda levam uns 3 segundos para montar a grade.

## Estrutura do projeto

- `src/main.rs` — inicia o aplicativo
- `src/i18n.rs` e `po/*.po` — idiomas: tradução, detecção do idioma do sistema, datas, números e tamanhos
- `src/window.rs` — janela, barra de ferramentas, abas, ações e atalhos
- `src/tab.rs` — uma aba: visualizações, histórico, busca, Ctrl+L, status
- `src/sidebar.rs` — Locais, Marcadores, Dispositivos, Lixeira, Etiquetas
- `src/column_view.rs` — visualização em colunas
- `src/folder_view.rs` — visualizações Lista (com triângulos), Ícones e Galeria (e resultados da busca)
- `src/item_view.rs` — teclas, menu de contexto e renomear (comum às visualizações)
- `src/pathbar.rs` — barra de caminho clicável
- `src/preview.rs` — painel de pré-visualização
- `src/audio.rs` — player de música do painel de pré-visualização
- `src/quicklook.rs` — pré-visualização rápida (barra de espaço)
- `src/svg_preview.rs` — SVG como imagem com segurança: limpeza, limites e desenho num processo separado
- `src/editor.rs` — editar textos: o que pode ser editado e o salvamento seguro
- `src/editor_window.rs` — janela de edição (salvar, manter cópia, buscar, aviso ao fechar)
- `src/terminal.rs` — terminal integrado (VTE): painel, abas, teclas, soltar arquivos, plano B com o terminal do sistema
- `src/archive.rs` — comprimir (zip, tar, tar.gz, tar.bz2, tar.xz) e extrair (os mesmos e gz, bz2, xz)
- `src/archive_browse.rs` — “Ver conteúdo” de arquivos comprimidos (processo separado, com limites) e arrastar itens para extrair
- `src/compress_dialog.rs` — janela “Comprimir” (nome, formato, compressão)
- `src/batch_rename.rs` — renomear vários itens a partir de um exemplo
- `src/compare.rs` — comparar e sincronizar pastas
- `src/file_diff.rs` — comparar dois arquivos de texto, lado a lado
- `src/git.rs` — projetos Git: achar o projeto, leitura num processo separado (com limites) e conferência do que ele responde
- `src/git_panel.rs` — selo na barra de caminho e painel “Projeto Git” (alterações, último commit, comparação)
- `src/git_lists.rs` — ler branches, histórico e remotos
- `src/git_windows.rs` — janelas Branches, Histórico e Remotos
- `src/duplicates.rs` — achar arquivos duplicados e escolher o que vai para a Lixeira
- `src/provenance.rs` — de onde veio o arquivo e com o que foi aberto
- `src/palette.rs` — paleta de comandos (Ctrl+P)
- `src/frecency.rs` — memória de pastas e índice da pasta pessoal (para a paleta)
- `src/shelf.rs` — Prateleira
- `src/search.rs` — busca por nome, expressão regular, tipo, tamanho e data
- `src/search_filters.rs` — barra de filtros da busca
- `src/file_ops.rs` — copiar, mover, lixeira, renomear, comprimir, área de transferência
- `src/jobs.rs` — fila de operações: janela de andamento, pausar, cancelar, limite de velocidade
- `src/conflict.rs` — janela “Item já existe” (substituir, mesclar, manter ambos, pular)
- `src/admin.rs` — fazer como administrador (pkexec) o que falhou por falta de permissão
- `src/oplog.rs` — histórico de operações (gravar e ler)
- `src/history.rs` — janela do histórico de operações
- `src/dnd.rs` — arrastar e soltar
- `src/properties.rs` — janela de propriedades
- `src/thumbnails.rs` — miniaturas (cache do freedesktop + geração com gdk-pixbuf; SVG pelo `svg_preview.rs`)
- `src/render.rs` — cores do tema para a seleção cinza, a seta ">" e as miniaturas
- `src/undo.rs` — desfazer/refazer
- `src/trash.rs` — Lixeira: colocar de volta e esvaziar
- `src/transition.rs` — efeito de deslizar ao entrar/voltar de pastas
- `src/settings.rs` — preferências, visualização por pasta, sessão e servidores recentes
- `src/photo_info.rs` — dados das fotos (EXIF)
- `src/connect_server.rs` — Conectar a Servidor
- `src/listing.rs`, `src/util.rs` — leitura de pastas e funções auxiliares
- `colunas.desktop` e `install.sh` — atalho no menu e instalação

## Licença

Distribuído sob a licença MIT. Veja o arquivo [LICENSE](LICENSE).
