# Term list for the Brazilian Portuguese catalog (policy 3.2).
# Brazilian Portuguese. pt-PT and the other regions of Portuguese read this catalog too (#3019):
# the spelling is shared since the 1990 agreement, and only vocabulary differs.
# Every term of docs/dev/glossary.md "UI terms", then the common verbs. A term follows what Windows
# Explorer calls the same thing, unless the glossary's Notes say NextFiler means something else.
# Labels and commands use the infinitive ("Copiar", "Renomear"); the user is addressed as "você"
# where a sentence needs it, but a sentence without a subject is preferred.
# Plurals: Portuguese [one] also covers 0, so a [one] variant always writes { $count }, never "1".
#
# pane = painel
# details pane = painel de detalhes
# preview = visualização
# Preview Pane = painel de visualização
# tab = guia
# tree = árvore
# file list = lista de arquivos
# standard folders = pastas padrão
# address bar = barra de endereços
# folder bar = barra de pastas
# drive = unidade
# status bar = barra de status
# toolbar = barra de ferramentas
# Home = Início
# bookmark = favorito
# Pinned = Fixados; add to Pinned = fixar; remove pin = desafixar
# synced folder = pasta sincronizada
# tag = etiqueta
# temporary tag = etiqueta temporária
# mark = marca; to mark = marcar (never "selecionar": a mark is not the selection)
# selection = seleção; to select = selecionar (never "marcar")
# job = tarefa
# Job List = Lista de tarefas
# attention = Avisos
# Recycle Bin = Lixeira
# Virtual Trash = Lixeira virtual
# trash (of a cloud service) = lixeira
# permanently delete = excluir permanentemente
# Undo = Desfazer
# Redo = Refazer
# Restore = Restaurar
# archive = arquivo compactado (never "arquivo" alone, which is a file)
# compress = compactar
# extract = extrair
# expand (a tree node) = expandir
# collapse (a tree node) = recolher
# batch rename = renomeação em lote
# rename = renomear
# connect = conectar; connection = conexão
# credentials = credenciais
# private key = chave privada
# SSH agent = agente SSH
# host key = chave do host
# server certificate = certificado do servidor
# anonymous connection = conexão anônima
# sign in = entrar; sign out = sair
# incremental search = pesquisa incremental
# search = pesquisar; pesquisa
# filter = filtro
# instant filter (also "quick filter") = filtro rápido
# held filter = filtro retido
# saved filter = filtro salvo
# unattended = autônomo
# edit in place = edição no local
# command bar = barra de comandos
# mask = máscara
# exclude (from a copy or a listing) = deixar de fora; exclusion = exclusão ("padrões de exclusão")
#   (the verb "excluir" alone is delete, as in Windows; never use it for exclude)
# sort = classificar
# group = agrupar
# hidden files = arquivos ocultos
# key bindings = atribuição de teclas
# keyboard shortcuts = atalhos de teclado
# create shortcut = criar atalho
# user command = comando do usuário
# alias = alias
# command palette = paleta de comandos
# viewer = visualizador
# editor = editor
# diff tool = ferramenta de comparação
# network drive = unidade de rede
# properties = propriedades
# settings = configurações
# default = padrão
# item = item (plural itens)
# new folder = nova pasta
#
# file = arquivo
# folder = pasta
# copy = copiar
# move = mover
# cut = recortar
# paste = colar
# delete = excluir
# overwrite = substituir
# skip = ignorar
# open = abrir
# save = salvar
# browse = procurar
# OK = OK
# Cancel = Cancelar
# Close = Fechar
# Apply = Aplicar
# tab set = conjunto de guias
# duplicate (make a copy) = duplicar
# lift (folder contents) = elevar
# token (of batch rename) = código (never "curinga", which is a wildcard)
# wildcard = curinga
# endpoint = ponto de extremidade
# mount (as a drive letter) = montar
# safely remove (a drive) = remover com segurança
# place / location (Go to place, Go to location) = lugar / local
# upload = carregar
# download = baixar
# sweep (dead tag assignments) = limpar
# bulk create = criação em massa
# slideshow = apresentação de slides
# single pane / dual pane = painel único / painel duplo
# shift (a timestamp) = ajustar (never "mover", which is move)
# remote file = arquivo remoto
# Folder Tree (menu) = Árvore de pastas
# checked (a list item, which is a mark) = marcado
# checked (a check box of a dialog) = ativado
# operation = operação
# retry = Tentar novamente
# backup (settings category) = Backup
# system tray = área de notificação
# verification = verificação
# icons = ícones
# drag and drop = arrastar e soltar
# permissions = permissões
# theme / font / appearance = tema / fonte / aparência
# domain / share (SMB) = domínio / compartilhamento
# reconnect / disconnected = reconectar / desconectado
# date created / date modified / date taken = data de criação / data de modificação / data da foto
# counter / step / pad = contador / incremento / preencher
# find / replace with = localizar / substituir por
# quota = cota
# pattern = padrão de nome (pattern of names; "padrão" alone is the default)
# volume label = rótulo do volume
# shared link = link compartilhado
# split / join = dividir / unir
# Continue = Continuar
# Advanced = Avançado
# password = senha
# file folder (type) = pasta de arquivos
# hard link / junction / symbolic link = link físico / junção / link simbólico
# Tools (menu) = Ferramentas
# unmount = desmontar
# encoding = codificação
# Operation Log = Log de operações
# Notification History = Histórico de notificações
# clipboard history = histórico da área de transferência
# presets = predefinições
# Linked Navigation Sync = Sincronização de navegação
# prefix / suffix / digits / extension = prefixo / sufixo / dígitos / extensão
# a pinned item = item fixado
# Bookmarks (menu) = Favoritos
# directory = diretório
# layout = layout
# File Explorer = Explorador de Arquivos
# eject = remover com segurança
# Toggle (a command name) = Mostrar/ocultar (a view part) / Alternar (a mode)
# metadata = metadados
# grid view = exibição em grade
# pause = pausar; paused = pausado
# checksum file = arquivo de soma de verificação
# date samples = A:M:D / A-M-D (ano, mês, dia); H:M:S and HHMM stay (hora, minuto, segundo)
# settings page View = Exibir; Filter > Presets = Filtro > Predefinições
# timestamp = data e hora
# Undo History = Histórico de desfazer
# "{ $count } more not shown" = Não exibidos: { $count }
#
# Key names stay as the key bindings and the keyboard shortcut list spell them, which is code:
# Ctrl, Shift, Alt, Esc, Enter, Delete, Backspace (policy 4.1).

menu-file = Arquivo(&F)
menu-register-folder = Adicionar aos favoritos(&B)
menu-unregister-folder = Remover dos favoritos(&B)
menu-pin-add = Fixar(&P)
menu-pin-remove = Desafixar(&P)
menu-show-registered-folders = Favoritos(&L)
menu-tags-submenu = Etiquetas(&G)
menu-tags-clear = Remover todas as etiquetas(&C)
menu-tags-new-temporary = Agrupar em nova etiqueta temporária(&T)
menu-tags-manage = Gerenciar etiquetas(&M)...
menu-tags-rules = Regras de etiquetagem automática(&R)...
menu-tags-sweep = Limpar atribuições ausentes(&W)...
menu-tags-empty = Nenhuma etiqueta
tags-menu-truncated = Não exibidos: { $count }
toast-tags-disabled = As etiquetas de arquivo estão desativadas (Configurações > Exibir > Etiquetas de arquivo)
toast-tags-recycle-bin = Itens da Lixeira não podem ser etiquetados
toast-tags-no-target = Nada para etiquetar
toast-tags-save-failed = Não foi possível salvar as etiquetas; a alteração será perdida.
toast-tags-sweep-none = Nenhuma atribuição para limpar
toast-tags-sweep-done = { $count ->
    [one] { $count } atribuição limpa
   *[other] { $count } atribuições limpas
}
toast-tag-temporary-created = { $count ->
    [one] { $count } item agrupado na etiqueta temporária "{ $name }" (descartada ao sair)
   *[other] { $count } itens agrupados na etiqueta temporária "{ $name }" (descartada ao sair)
}
toast-folder-registered = Adicionado aos favoritos
toast-folder-unregistered = Removido dos favoritos
toast-pinned-added = Adicionado a Fixados
toast-pinned-removed = Item desafixado
toast-pinned-removed-count = { $count ->
    [one] { $count } item desafixado
   *[other] { $count } itens desafixados
}
toast-no-registered-folders = Nenhum favorito
toast-readonly-location = Este local é somente leitura
toast-synthetic-view-not-writable = Não é possível criar ou duplicar itens em resultados de pesquisa ou exibições de etiquetas
toast-duplicate-parent-unknown = Não é possível duplicar: não foi possível determinar a pasta pai de alguns itens
toast-duplicate-invalid-count = Não foi possível ler o número de cópias: "{$count}" (digite um número inteiro de 1 a {$max})
toast-transfer-masked-into-self = Uma pasta com o filtro retido aplicado não pode ser transferida para si mesma nem para suas subpastas
toast-transfer-excluded-into-self = Uma pasta não pode ser copiada nem movida com exclusões para si mesma nem para suas subpastas
toast-rename-pinned = Itens fixados não podem ser renomeados
toast-rename-synced-root = Pastas sincronizadas não podem ser renomeadas aqui
toast-synced-root-not-movable = Pastas sincronizadas não podem ser movidas aqui
toast-rename-scattered = Itens em serviços ou conexões diferentes não podem ser renomeados juntos
toast-move-into-new-folder-failed = Não foi possível mover os itens selecionados
toast-compress-unsupported = A compactação não é compatível com este local
toast-virtual-trash-not-created = A Lixeira virtual ainda não foi usada. Ao excluir de um local sem Lixeira, os itens são movidos para cá.
toast-compress-no-parent = Não é possível compactar uma raiz: não há pasta pai para colocar o arquivo compactado
toast-compress-scattered = Itens em pastas diferentes não podem ser compactados juntos
toast-compress-dest-is-source = Não é possível usar o nome de um item que está sendo compactado
toast-compress-password-unsupported = {$format} não aceita senhas; limpe a senha ou escolha um formato que aceite
toast-extract-unsupported = A extração não é compatível com este local
toast-split-unsupported = A divisão não é compatível com este local
toast-split-needs-single-file = Selecione um único arquivo para dividir
toast-split-invalid-size = Não foi possível ler o tamanho da parte: {$size}
toast-join-unsupported = A união não é compatível com este local
toast-join-needs-single-file = Selecione uma única parte para unir
toast-join-not-a-part = Não é uma parte numerada (.001, .002, ...): {$name}
toast-attr-unsupported = A alteração de atributos não é compatível com este local
toast-unblock-unsupported = O desbloqueio não é compatível com este local
toast-unblock-done = {$count ->
    [one] {$count} item desbloqueado
   *[other] {$count} itens desbloqueados
}
toast-properties-unsupported = Exibir propriedades não é compatível com este local
toast-timestamp-unsupported = A alteração de data e hora não é compatível com este local
toast-timestamp-shift-skipped = {$count ->
    [one] Não foi possível ajustar {$count} item (a data e hora original é desconhecida ou o resultado fica fora do intervalo compatível)
   *[other] Não foi possível ajustar {$count} itens (a data e hora original é desconhecida ou o resultado fica fora do intervalo compatível)
}
toast-undo-nothing = Nada mais a desfazer
toast-redo-nothing = Nada mais a refazer
toast-undo-not-reversible = A última operação não pode ser desfeita
toast-redo-not-reversible = Esta operação não pode ser refeita
toast-undo-links-overwritten = { $count ->
    [one] { $count } link que substituiu itens foi mantido
   *[other] { $count } links que substituíram itens foram mantidos
}
toast-undo-target-missing = Destino não encontrado; operação removida do histórico
toast-redo-target-missing = Destino não encontrado; operação removida do histórico
toast-undo-selective-changed = O histórico mudou, então as operações selecionadas não foram desfeitas
toast-undo-selective-busy = Outro desfazer ou refazer ainda está em andamento, então as operações selecionadas não foram desfeitas
toast-undo-selective-done = { $count ->
    [one] { $count } operação desfeita
   *[other] { $count } operações desfeitas
}
toast-undo-selective-stopped = { $total ->
    [one] Interrompido após desfazer { $done } de { $total } operação
   *[other] Interrompido após desfazer { $done } de { $total } operações
}
# A second Recycle Bin operation that arrived while the shell's dialog of another one was open (#3092)
toast-recycle-bin-shell-op-busy = Não executado: outra operação da Lixeira está aguardando a caixa de diálogo. Feche essa caixa de diálogo e tente novamente
toast-clipboard-cut-local-only = Somente arquivos locais podem ser recortados para a área de transferência
toast-clipboard-copy-unsupported = Estes itens não podem ser copiados para a área de transferência
toast-clipboard-failed = Falha ao definir a área de transferência
toast-virtual-entries-failed = Falha ao listar os itens a transferir
# Itens que um arrastar ou uma cópia para a área de transferência para outro aplicativo deixa de fora porque o nome não pode ser usado na pasta em que esse aplicativo grava (#3235). $name é o primeiro deles, com sua posição entre os itens arrastados (como "folder\..\x.bat").
toast-virtual-entries-omitted = { $count ->
    [one] “{$name}” não foi repassado: o nome não pode ser usado na pasta de destino
   *[other] {$count} itens, como “{$name}”, não foram repassados: os nomes não podem ser usados na pasta de destino
}
toast-create-dirs-done = {$created ->
    [one] {$created} pasta criada
   *[other] {$created} pastas criadas
}
toast-create-dirs-done-skipped = {$created ->
    [one] {$created} pasta criada (ignoradas: {$skipped})
   *[other] {$created} pastas criadas (ignoradas: {$skipped})
}
toast-create-dirs-partial = Criadas: {$created}, ignoradas: {$skipped}, falhas: {$failed}: {$first} ({$reason})
toast-create-dirs-invalid = Nome de pasta inválido: {$item}
toast-create-dirs-empty = Nenhum nome de pasta a criar
toast-create-dirs-move-needs-single = Mover a seleção só está disponível ao criar uma única pasta
toast-path-copied = Copiado para a área de transferência ({$count})
toast-path-copied-short-fallback = Copiado para a área de transferência ({$count}). Não foi possível converter para o formato 8.3 e foram copiados como estão: {$fallback}
toast-dir-tree-copied = Estrutura de pastas copiada ({$count})
toast-dir-tree-copied-partial = Estrutura de pastas copiada ({$count}). Pastas que não puderam ser lidas e não foram incluídas: {$unreadable}
toast-dir-tree-empty = Não há pastas para copiar
toast-clipboard-paste-failed = Não é possível colar neste local
toast-clipboard-paste-fetch-failed = Falha ao obter os dados a colar
toast-paste-into-folder-unavailable = Selecione uma única pasta na lista para colar nela
toast-shortcut-local-only = Atalhos só podem ser criados em pastas locais
toast-link-local-only = Links só podem ser criados entre pastas locais
toast-new-local-only = Modelos só podem ser usados em pastas locais
toast-smart-paste-local-only = Arquivos só podem ser criados a partir de texto ou imagens em pastas locais
toast-smart-paste-unsupported-image = Este formato de imagem não pode ser colado
toast-bulk-create-local-only = Vários arquivos só podem ser criados em pastas locais
toast-bulk-create-done = {$created ->
    [one] {$created} arquivo criado
   *[other] {$created} arquivos criados
}
toast-bulk-create-partial = Criados: {$created}, falhas: {$failed}: {$first} ({$reason})
bulk-create-title = Criar vários arquivos
bulk-create-kind-label = Tipo:
bulk-create-kind-empty = Arquivo vazio
new-file-default-name = Novo arquivo
bulk-create-prefix-label = Prefixo:
bulk-create-suffix-label = Sufixo:
bulk-create-start-label = Início:
bulk-create-width-label = Dígitos:
bulk-create-count-label = Número:
bulk-create-ext-label = Extensão:
bulk-create-col-name = Nome
bulk-create-col-status = Status
bulk-create-status-create = Criar
bulk-create-status-exists = Já existe
bulk-create-status-invalid = Nome inválido
bulk-create-summary-ok = {$count ->
    [one] {$count} arquivo será criado
   *[other] {$count} arquivos serão criados
}
bulk-create-summary-blocked = Não é possível criar (já existentes: {$exists}, inválidos: {$invalid})
bulk-create-error-start = Digite um número para Início
bulk-create-error-start-too-large = Início é grande demais (os números estourariam o limite)
bulk-create-error-width = Digite 0–{$max} para Dígitos
bulk-create-error-count = Digite 1–{$max} para Quantidade
toast-terminal-local-only = Um terminal só pode ser aberto em pastas locais
toast-explorer-local-only = O Explorador de Arquivos só pode ser aberto para pastas locais
toast-eject-done = Já é seguro remover { $drive }
toast-eject-in-use = Não é possível remover { $drive }: está em uso
toast-eject-in-use-by = Não é possível remover { $drive }: está em uso ({ $name })
toast-eject-not-removable = { $drive } não é uma unidade removível
toast-eject-rejected = O Windows recusou a remoção de { $drive }
toast-eject-failed = Não foi possível remover { $drive }
toast-eject-busy = A remoção de { $drive } já está em andamento
toast-eject-no-drive = O local atual não está em uma unidade local
toast-mount-done = Montado { $path } como { $drive }
toast-mount-in-use = { $drive } já está em uso
toast-mount-failed = Não foi possível montar como { $drive }
toast-mount-not-local = Somente uma pasta local pode ser montada como unidade
toast-unmount-done = Desmontado { $drive }
toast-unmount-not-mounted = { $drive } não está montada
toast-unmount-not-subst = Não é possível desmontar { $drive } aqui: não foi criada pela montagem de uma pasta
toast-unmount-failed = Não foi possível desmontar { $drive }
toast-unmount-no-drive = O local atual não está em uma letra de unidade
toast-map-network-drive-done = Conectado { $drive } a { $path }
toast-map-network-drive-done-letter = Unidade de rede mapeada em { $drive }
toast-map-network-drive-failed = Não foi possível mapear a unidade de rede: { $reason }
toast-disconnect-network-drive-done = Desconectado { $drive } ({ $path })
toast-disconnect-network-drive-not-connected = A unidade de rede já está desconectada
toast-disconnect-network-drive-in-use = A unidade de rede está em uso e não pode ser desconectada
toast-disconnect-network-drive-busy = A desconexão de { $drive } já está em andamento
toast-disconnect-network-drive-changed = Não desconectado: { $drive } agora aponta para outro compartilhamento
toast-disconnect-network-drive-failed = Não foi possível desconectar { $drive } (erro { $code })
toast-disconnect-not-network = { $drive } não é uma unidade de rede
toast-disconnect-no-drive = O local atual não está em uma letra de unidade
confirm-force-disconnect-title = Desconectar unidade de rede
confirm-force-disconnect-body = { $drive } ({ $path }) tem arquivos abertos. Desconectar à força pode descartar alterações não salvas. Desconectar mesmo assim?
mount-letter-menu-empty = Nenhuma letra de unidade livre
toast-viewer-not-configured = Nenhum aplicativo visualizador registrado
toast-viewer-file-only = Somente arquivos podem ser abertos no visualizador
toast-viewer-local-only = Somente arquivos locais podem ser abertos no visualizador
toast-viewer-no-rule-matched = Nenhum visualizador registrado para este arquivo
toast-viewer-command-too-long = A linha de comando é longa demais para iniciar o visualizador
toast-open-rule-command-too-long = A linha de comando é longa demais para iniciar o aplicativo deste arquivo
toast-edit-file-only = Somente arquivos podem ser abertos para edição
toast-edit-local-only = Somente arquivos locais podem ser abertos para edição
toast-edit-too-long = Itens demais para abrir de uma vez. Selecione menos arquivos.
toast-edit-remote-multiple = Edite arquivos remotos um de cada vez
toast-edit-not-writable = Arquivos que não podem ser carregados de volta não podem ser editados
toast-remote-edit-started = Editando "{ $name }". Cada salvamento pedirá confirmação para carregar
toast-remote-open-read-only = Cópia somente leitura de "{ $name }" aberta. Para editar e salvar de volta, use Editar (E).
toast-remote-open-read-only-no-write-back = Cópia somente leitura de "{ $name }" aberta. As alterações não podem ser salvas de volta neste local.
toast-remote-edit-kept = Edições não carregadas mantidas: { $path }
toast-diff-not-configured = Nenhuma ferramenta de comparação definida (Configurações > Comparação)
toast-diff-too-many = Marque no máximo dois itens para comparar
toast-diff-other-too-many = Marque no máximo um item no outro painel
toast-diff-needs-two = Escolha dois itens para comparar
toast-diff-kind-mismatch = Não é possível comparar um arquivo e uma pasta
toast-diff-remote-folder = Somente pastas locais podem ser comparadas
toast-diff-too-long = A linha de comando é longa demais
toast-diff-not-fetchable = Os itens daqui não podem ir para a ferramenta de comparação
toast-user-command-not-configured = Nenhum comando externo registrado
toast-user-command-none-for-target = Nenhum comando externo corresponde aos itens selecionados
toast-user-command-local-only = Somente itens locais podem ser passados a comandos externos
toast-user-command-missing-value = Nenhum destino disponível para { $macro_name }
toast-user-command-failed = Falha ao iniciar o comando externo
toast-user-command-multi-valued-workdir = { $macro_name } no diretório de trabalho aponta para mais de um item
toast-user-command-unknown-alias = O comando do usuário atribuído a esta tecla não existe mais
toast-command-sequence-stopped = Etapas em execução interrompidas
toast-command-sequence-failed = Interrompido: falha em { $step }
toast-command-sequence-cancelled = Interrompido: { $step } foi cancelado
toast-command-sequence-after-dialog = Interrompido após a caixa de diálogo { $step }
toast-command-sequence-disabled = { $step } não está disponível agora
user-commands-truncated = Não exibidos: { $count }
user-command-input-title = Entrada para { $name }
open-with-truncated = Não exibidos: { $count }
mark-preset-truncated = Não exibidos: { $count }
filter-preset-today = Modificados hoje
filter-preset-this-week = Modificados esta semana (a partir de segunda-feira)
filter-preset-this-month = Modificados este mês
filter-preset-min-1mb = 1 MB ou mais
filter-preset-min-10mb = 10 MB ou mais
filter-preset-min-100mb = 100 MB ou mais
saved-filter-menu-empty = Nenhum filtro salvo (adicione um em Configurações > Filtro > Predefinições)
tab-rename-title = Nome da guia (deixe vazio para usar o nome da pasta)
tab-set-menu-empty = Nenhum conjunto de guias salvo
tab-set-save-title = Salvar conjunto de guias
tab-set-overwrite-confirm = Substituir "{ $name }"?
tab-set-delete-confirm = Excluir o conjunto de guias "{ $name }"?
toast-tab-set-saved = Conjunto de guias "{ $name }" salvo
toast-tab-set-saved-excluded = { $count ->
    [one] { $count } guia ignorada; conjunto "{ $name }" salvo
   *[other] { $count } guias ignoradas; conjunto "{ $name }" salvo
}
toast-tab-set-nothing-to-save = Nenhuma guia pode ser salva (guias da nuvem e de resultados de pesquisa não são salvas)
toast-tab-set-deleted = Conjunto de guias "{ $name }" excluído
toast-tab-set-save-failed = Não foi possível salvar o conjunto de guias
toast-tab-set-limit = { $count ->
    [one] Você pode salvar até { $count } conjunto de guias. Exclua um de que não precise mais ou salve sobre um nome existente
   *[other] Você pode salvar até { $count } conjuntos de guias. Exclua um de que não precise mais ou salve sobre um nome existente
}
toast-preview-encoding-unavailable = A codificação de texto só pode ser escolhida enquanto um texto é exibido
toast-preview-load-full-unavailable = Só há mais para carregar enquanto a visualização mostra um texto truncado
toast-preview-load-full-limit = Este arquivo é grande demais para exibir mais na visualização
toast-preview-load-excluded-unavailable = O carregamento só está disponível enquanto a visualização mostra um arquivo retido por um padrão de exclusão
toast-preview-window-open-failed = Não foi possível abrir a visualização em uma janela separada
toast-preview-image-unavailable = Girar, inverter e ampliar só funcionam enquanto uma imagem é exibida
toast-preview-copy-image-failed = Não foi possível copiar a imagem para a área de transferência
toast-preview-image-copied = Imagem copiada
toast-preview-copy-text-unavailable = O texto só pode ser copiado enquanto a visualização mostra texto
toast-preview-copy-text-no-selection = Nada selecionado. Arraste para selecionar texto ou mantenha Alt pressionado ao arrastar para selecionar um bloco
toast-preview-copy-text-failed = Não foi possível copiar o texto para a área de transferência
toast-preview-advance-no-more = Não há mais arquivos nesta pasta
toast-preview-advance-unavailable = Mostre primeiro o painel de visualização
toast-preview-slideshow-started = { $seconds ->
    [one] Apresentação de slides iniciada (a cada { $seconds } segundo)
   *[other] Apresentação de slides iniciada (a cada { $seconds } segundos)
}
toast-preview-slideshow-stopped = Apresentação de slides interrompida
toast-preview-slideshow-ended = Apresentação de slides concluída
toast-archive-encoding-no-target = Selecione um arquivo compactado ou execute isto dentro de um arquivo compactado
toast-archive-encoding-unsupported = Este formato armazena a codificação dos nomes de arquivo
toast-archive-encoding-applied = Os nomes de arquivo do arquivo compactado agora são lidos como { $encoding }
toast-archive-password-no-target = Selecione um arquivo compactado ou execute isto dentro de um arquivo compactado
toast-archive-password-unsupported = Este formato não aceita senha
toast-archive-password-not-keyable = Nome do arquivo compactado incomum demais para uma senha
toast-archive-password-stored = Senha de "{ $name }" armazenada para esta sessão
toast-pane-sync-needs-dual = A sincronização de painéis exige a exibição de painel duplo
toast-nav-sync-on = Sincronização de navegação ativada
toast-nav-sync-off = Sincronização de navegação desativada
toast-nav-sync-needs-dual = A sincronização de navegação exige a exibição de painel duplo
toast-nav-sync-unreachable = O outro painel não acompanhou: nenhum local correspondente
toast-nav-sync-missing = O outro painel não acompanhou: pasta não encontrada
toast-nav-sync-locked = O outro painel não acompanhou: a guia está bloqueada
toast-device-wait = Aguardando {$name}. Um dispositivo bloqueado não pode ser lido. Se estiver bloqueado, desbloqueie-o
toast-tree-lock-on = Árvore bloqueada (Enter abre a pasta)
toast-tree-lock-off = Árvore desbloqueada
toast-pane-swap-needs-dual = Trocar os painéis exige a exibição de painel duplo
toast-pane-focus-needs-dual = Alternar entre painéis exige a exibição de painel duplo
toast-compare-needs-dual = A comparação de pastas exige a exibição de painel duplo
toast-compare-synthetic-view = Somente pastas reais podem ser comparadas
toast-compare-marked = {$count ->
    [one] {$count} item correspondente marcado
   *[other] {$count} itens correspondentes marcados
}
toast-compare-unreadable = {$count ->
    [one] Não foi possível ler {$count} arquivo para comparar o conteúdo
   *[other] Não foi possível ler {$count} arquivos para comparar o conteúdo
}
toast-compare-view-changed = A exibição mudou durante a comparação, então nada foi marcado
toast-compare-cancelled = A comparação de conteúdo foi cancelada, então nada foi marcado
menu-file-new-window = Nova janela(&N)
menu-file-exit = Sair(&X)
menu-file-open = Abrir(&O)
menu-open-in-new-tab = Abrir em nova guia(&N)
menu-open-in-other-pane = Abrir no outro painel(&H)
menu-tab-new = Nova guia(&T)
menu-tab-duplicate = Duplicar guia(&D)
menu-tab-move-to-other-pane = Mover guia para o outro painel(&M)
menu-tab-copy-to-other-pane = Copiar guia para o outro painel(&Y)
menu-tab-toggle-lock = Bloquear guia(&K)
menu-tab-rename = Renomear guia…(&N)
menu-tab-color = Cor da guia(&V)
menu-tab-color-none = Nenhuma(&N)
menu-tab-close = Fechar guia(&C)
menu-tab-close-others = Fechar outras guias(&O)
menu-tab-close-left = Fechar guias à esquerda(&L)
menu-tab-close-right = Fechar guias à direita(&R)
menu-tab-reopen-closed = Reabrir guia fechada(&U)
menu-tab-set-save = Salvar conjunto de guias…(&S)
menu-tab-set-open = Abrir conjunto de guias…(&P)
menu-file-properties = Alterar atributos(&A)
menu-create-shortcut = Criar atalho(&S)
menu-create-link = Criar link(&L)
menu-bulk-create = Criar vários arquivos(&B)...
menu-shell-more = Mais(&W)
menu-dir = Diretório(&D)
menu-dir-new = Novo(&N)
menu-dir-new-with-selection = Mover seleção para nova pasta(&M)
menu-new-submenu = Novo(&N)
menu-new-folder-item = Pasta(&F)
menu-new-file-item = Arquivo vazio(&E)
menu-edit = Editar(&E)
menu-edit-copy = Copiar(&C)
menu-edit-move = Mover(&M)
menu-edit-delete = Excluir(&D)
menu-edit-delete-permanent = Excluir permanentemente(&E)
menu-edit-rename = Renomear(&R)
menu-batch-rename = Renomeação em lote(&A)...
menu-clipboard-copy = Copiar para a área de transferência(&K)
menu-clipboard-cut = Recortar para a área de transferência(&T)
menu-copy-path-submenu = Copiar caminho(&P)
menu-mark-submenu = Selecionar e marcar(&S)
menu-recycle-bin-submenu = Lixeira(&N)
menu-layout-submenu = Layout(&L)
menu-preview-submenu = Visualização e detalhes(&P)
menu-icon-size-submenu = Tamanho dos ícones(&Z)
menu-filter-submenu = Filtro(&F)
menu-archive-submenu = Arquivo compactado(&C)
menu-analysis-submenu = Análise de pastas(&F)
menu-verify-submenu = Verificação(&V)
menu-modify-files-submenu = Modificar arquivos(&M)
menu-drives-submenu = Unidades(&D)
menu-copy-path = Copiar caminho completo(&P)
menu-copy-name = Copiar nome(&N)
menu-copy-parent-path = Copiar caminho da pasta(&F)
menu-copy-path-quoted = Copiar caminho completo entre aspas(&Q)
menu-copy-path-forward-slash = Copiar com barras normais(&S)
menu-copy-path-double-backslash = Copiar com barras invertidas duplas(&B)
menu-copy-path-extended = Copiar forma de caminho longo(&L)
menu-copy-path-short = Copiar forma curta 8.3(&8)
menu-copy-dir-tree = Copiar estrutura de pastas (relativa)(&D)
menu-clipboard-paste = Colar da área de transferência(&V)
menu-paste-into-folder = Colar na pasta selecionada(&J)
menu-clipboard-paste-history = Colar do histórico da área de transferência(&9)...
menu-lift-contents = Elevar conteúdo da pasta(&L)
menu-edit-restore = Restaurar(&U)
menu-edit-restore-all = Restaurar tudo(&L)
menu-edit-empty-recycle-bin = Esvaziar Lixeira(&S)
menu-go-recycle-bin = Abrir Lixeira(&T)
menu-go-virtual-trash = Abrir Lixeira virtual(&V)...
menu-edit-undo = Desfazer(&Z)
menu-edit-redo = Refazer(&Y)
menu-edit-undo-history = Histórico de desfazer(&8)...
menu-edit-select-all = Selecionar tudo(&A)
menu-mark-pattern = Marcar por padrão de nome(&G)...
menu-mark-pattern-preset = Marcar por predefinição(&Q)...
menu-mark-pattern-toggle = Alternar última marca por padrão de nome(&O)
menu-mark-invert = Inverter marcas(&I)
menu-mark-restore = Restaurar marcas(&X)
menu-mark-to-end = Marcar do cursor até o fim(&1)
menu-mark-to-start = Marcar do início até o cursor(&2)
menu-mark-range-from-last = Marcar intervalo desde a última marca(&3)
menu-mark-same-extension = Marcar mesma extensão(&4)
menu-mark-same-basename = Marcar mesmo nome base(&5)
menu-mark-copy-to-other = Copiar marcas para o outro painel(&6)
menu-mark-copy-from-other = Copiar marcas do outro painel(&7)
menu-compare-mark = Marcar por comparação de pastas(&W)...
menu-folder-sync = Sincronizar pastas(&H)...
menu-view = Exibir(&V)
menu-view-refresh = Atualizar(&R)
menu-view-auto-update = Pausar atualização automática(&A)
menu-view-nav-sync = Sincronização de navegação(&2)
menu-view-single-pane = Painel único(&I)
menu-view-dual-pane = Painel duplo(&E)
menu-view-tree = Árvore de pastas(&T)
menu-tree-reveal-current = Expandir até a pasta atual(&E)
menu-tree-collapse-all = Recolher tudo(&C)
menu-tree-collapse-others = Recolher tudo, exceto a pasta atual(&O)
menu-tree-filter = Filtrar árvore(&F)
menu-tree-lock = Bloquear árvore(&5)
menu-view-toolbar = Barra de ferramentas(&O)
menu-view-status-bar = Barra de status(&B)
menu-view-folder-bar = Barra de pastas(&6)
menu-view-grid = Exibição em grade(&G)
menu-view-icon-size-medium = Ícones médios(&M)
menu-view-icon-size-large = Ícones grandes(&L)
menu-view-icon-size-extra-large = Ícones extra grandes(&X)
menu-view-sort-menu = Classificar por(&V)...
menu-view-group-menu = Agrupar por(&U)...
menu-view-show-hidden = Mostrar arquivos ocultos(&H)
menu-view-flatten-subfolders = Incluir subpastas(&J)
menu-view-suspend-global-hide = Suspender padrões sempre ocultos(&N)
menu-filter-preset = Filtrar por predefinição(&Q)...
menu-toggle-held-filter = Reter filtro(&K)
menu-toggle-held-filter-scope = Aplicar filtro retido às operações(&F)
menu-view-col-autofit = Ajustar esta coluna ao conteúdo(&F)
menu-view-col-autofit-all = Ajustar todas as colunas ao conteúdo(&A)
menu-view-preview = Painel de visualização(&P)
menu-view-info-pane = Painel de detalhes(&1)
menu-view-preview-window = Mostrar visualização em outra janela(&3)
menu-view-preview-window-topmost = Manter janela de visualização no topo(&4)
menu-preview-encoding = Reabrir com codificação(&C)…
menu-preview-load-full = Carregar o texto inteiro(&W)
menu-preview-load-excluded = Carregar este arquivo(&L)
menu-preview-rotate-left = Girar 90° à esquerda(&L)
menu-preview-rotate-right = Girar 90° à direita(&R)
menu-preview-flip-horizontal = Inverter na horizontal(&H)
menu-preview-flip-vertical = Inverter na vertical(&V)
menu-preview-zoom-actual = Tamanho real(&A)
menu-preview-zoom-fit = Ajustar à janela(&F)
menu-preview-copy-image = Copiar imagem(&C)
menu-preview-copy-text = Copiar seleção(&Y)
menu-preview-prev = Arquivo anterior(&P)
menu-preview-next = Próximo arquivo(&N)
menu-preview-slideshow = Apresentação de slides(&S)
menu-archive-encoding = Codificação de nome de arquivo compactado(&Z)…
menu-archive-password = Inserir senha do arquivo compactado(&Y)…
menu-view-refresh-context = Atualizar(&E)
menu-tools = Ferramentas(&T)
menu-find-empty-folders = Localizar pastas vazias(&E)
menu-folder-size = Calcular tamanho da pasta(&Z)
menu-folder-size-on-disk = Calcular uso em disco(&O)
menu-file-type-summary = Resumo por tipo de arquivo(&Y)...
menu-export-list = Exportar lista de arquivos(&L)...
menu-file-verify = Verificar arquivos(&V)...
menu-create-checksum = Criar arquivo de soma de verificação(&H)...
menu-verify-checksum = Verificar com arquivo de soma de verificação(&F)...
menu-convert-text = Converter codificação / quebras de linha do texto(&P)...
menu-rotate-image-left = Girar arquivo de imagem à esquerda(&5)
menu-rotate-image-right = Girar arquivo de imagem à direita(&6)
menu-sort-similar = Organizar em pastas semelhantes(&1)...
menu-compare-files = Comparar com ferramenta de comparação(&C)
menu-find-duplicates = Localizar arquivos duplicados(&D)...
menu-open-terminal = Abrir terminal aqui(&T)
menu-open-terminal-admin = Abrir terminal aqui como administrador(&A)
menu-open-in-explorer = Abrir no Explorador de Arquivos(&X)
menu-eject-drive = Remover unidade com segurança(&R)
menu-mount-as-drive = Montar como letra de unidade(&M)...
menu-mount-as-drive-submenu = Montar como letra de unidade(&Y)
menu-unmount-drive = Desmontar unidade(&W)
menu-map-network-drive = Mapear unidade de rede(&K)...
menu-disconnect-network-drive = Desconectar unidade de rede(&G)
menu-file-extract = Extrair(&U)...
menu-file-split = Dividir arquivo(&S)...
menu-file-join = Unir arquivos(&J)...
menu-file-unblock = Desbloquear(&I)
menu-user-commands = Comandos do usuário(&U)...
menu-notifications = Histórico de notificações(&N)...
menu-job-list = Lista de tarefas(&B)...
menu-operation-log = Log de operações(&Q)...
menu-settings = Configurações(&S)
menu-settings-open = Abrir configurações(&O)...
menu-settings-export = Exportar configurações(&E)...
menu-settings-import = Importar configurações(&I)...
menu-help = Ajuda(&H)
menu-help-shortcuts = Atalhos de teclado(&K)
menu-help-about = Sobre(&A)
status-processing = Processando... ({$count})
status-key-prefix-pending = { $keys } — aguardando a próxima tecla (Esc para cancelar)
status-preparing = Preparando...
status-items = { $count ->
    [one] {$count} item
   *[other] {$count} itens
}
status-auto-update-paused = Atualização automática pausada
status-nav-sync = Sincronizado
status-tree-locked = Árvore bloqueada
status-items-filtered = { $total ->
    [one] {$visible} / {$total} item
   *[other] {$visible} / {$total} itens
}
status-held-filter = Retido: {$query}
status-held-filter-scoped = Retido: {$query} (aplica-se às operações)
status-selection = { $count ->
    [one] {$count} selecionado ({$size})
   *[other] {$count} selecionados ({$size})
}
status-selection-simple = { $count ->
    [one] {$count} selecionado
   *[other] {$count} selecionados
}
status-folder-size = Tamanho da pasta {$size}
status-folder-size-partial = Tamanho da pasta {$size} (parcialmente ilegível)
status-folder-size-computing = Calculando tamanho da pasta... {$size}
status-folder-size-masked = Tamanho da pasta {$size} (máscara {$mask})
status-folder-size-masked-partial = Tamanho da pasta {$size} (máscara {$mask}, parcialmente ilegível)
status-folder-size-masked-computing = Calculando tamanho da pasta... {$size} (máscara {$mask})
folder-size-with-allocated = {$size} ({$allocated} em disco)
folder-size-with-allocated-dedup = {$size} ({$allocated} em disco, links físicos duplicados deixados de fora: {$links})
status-disk = Livre: {$free} / {$total}
drive-bar-tooltip = {$drive}  —  {$capacity}
drive-bar-tooltip-fs = {$drive}  —  {$fs}  —  {$capacity}
omnibar-filter-placeholder = Filtro (ex.: *.jpg size:>1MB m/…/)
omnibar-tree-filter-placeholder = Filtrar árvore (ex.: proj *.d m/…/)
omnibar-command-placeholder = Comando
omnibar-search-placeholder = Pesquisar
omnibar-mark-placeholder = Padrão de nome para marcar (*.txt, -D, m/…/, size:>1MB também funcionam)
omnibar-tabs-placeholder = Guia
omnibar-tabs-pane-left = Esquerda
omnibar-tabs-pane-right = Direita
omnibar-tabs-closed = Fechada
omnibar-go-placeholder = Ir para lugar (favoritos, fixados, unidades, pastas padrão, histórico)
omnibar-go-group-registered = Favoritos
omnibar-go-group-pinned = Fixados
omnibar-go-group-drive = Unidade
omnibar-go-group-builtin = Pasta
omnibar-go-group-history = Histórico
address-scheme-sftp = Transferência de arquivos SSH
address-scheme-ftp = FTP (sem criptografia)
address-scheme-ftps = FTP sobre TLS
address-scheme-webdav = WebDAV (HTTP sem criptografia)
address-scheme-davs = WebDAV (HTTPS)
address-scheme-s3 = Amazon S3 / compatível com S3 (HTTPS)
address-scheme-s3http = Compatível com S3 (HTTP sem criptografia)
address-scheme-seafile = Seafile (HTTPS)
address-scheme-seafilehttp = Seafile (HTTP sem criptografia)
address-scheme-mega = MEGA
toast-mark-pattern-missing = Nenhum padrão de nome informado para marcar
toast-mark-preset-none = Nenhuma predefinição registrada
toast-mark-restore-none = Nenhuma marca para restaurar
toast-mark-range-no-anchor = Marca de início do intervalo não encontrada
toast-mark-similar-no-cursor = Nenhum item sob o cursor
toast-isearch-mark-none = Nenhum item correspondente
toast-isearch-no-marks = Nenhum item marcado
toast-key-sequence-undefined = { $keys } não está atribuído a nada
toast-mark-copy-needs-dual = Copiar marcas requer a exibição em painel duplo
toast-mark-copy-synthetic-view = Somente pastas reais podem compartilhar marcas
toast-mark-copy-none = Nenhuma marca para copiar
toast-mark-copy-marked = { $count ->
    [one] { $count } item marcado
   *[other] { $count } itens marcados
}
toast-mark-pattern-unreadable-token = Não foi possível ler o valor de: { $tokens }
toast-mark-pattern-unsupported-token = Não pode ser usado para marcar: { $tokens }
toast-mark-pattern-awaiting-metadata = Lendo metadados antes de marcar…
toast-name-pattern-unterminated-regex = Feche a expressão regular com m/…/
toast-name-pattern-empty-regex = A expressão regular está vazia
toast-name-pattern-invalid-regex = Expressão regular inválida: {$reason}
breadcrumb-flyout-empty = Nenhuma subpasta
breadcrumb-flyout-truncated = Não exibidos: {$count}
cascade-dest-here = Esta pasta
cascade-dest-loading = Carregando…
cascade-dest-error = Não foi possível ler as subpastas
nav-history-truncated = Não exibidos: {$count}
clipboard-history-items = { $others ->
    [0] {$name}
   *[other] {$name} e mais {$others}
}
clipboard-history-kind-copy = Copiar
clipboard-history-kind-cut = Recortar
clipboard-history-row = {$time}  {$items} ({$kind})
clipboard-history-empty = Nenhum histórico da área de transferência
search-result-name = Pesquisa: {$term}
flatten-result-name = Com subpastas: {$name}
tag-view-name = Etiqueta: {$name}
tag-temporary-default-name = Conjunto de trabalho { $n }
tag-temporary-label = { $name } (temporária)
error-transfer-into-view = Não é possível copiar nem mover itens para resultados de pesquisa ou exibições de etiquetas
error-dest-root-relative-no-drive = Um destino que começa com \ é colocado na unidade da pasta de onde esta caixa de diálogo foi iniciada, mas essa pasta não está em uma unidade. Digite o caminho completo, por exemplo C:\pasta.
error-dest-relative-no-folder = Um destino digitado como nome é colocado na pasta de onde esta caixa de diálogo foi iniciada, mas esse local não é uma pasta em uma unidade. Digite o caminho completo, por exemplo C:\pasta.
error-dest-drive-relative = Não há suporte para um destino como D:pasta, sem \ depois da letra da unidade. Digite D:\pasta em vez disso.
error-root-not-transferable = Unidades e raízes de serviços de nuvem não podem ser copiadas nem movidas
error-root-not-deletable = Unidades e raízes de serviços de nuvem não podem ser excluídas
error-synced-root-not-deletable = Pastas sincronizadas não podem ser excluídas daqui. Para excluir a própria pasta, abra-a a partir do local real.
error-synced-root-not-movable = Pastas sincronizadas não podem ser movidas daqui (copiar funciona). Para mover a própria pasta, abra-a a partir do local real.
error-source-fs-unavailable = Não foi possível abrir o local de origem. Verifique a conexão ou o estado de entrada
error-source-rows-unresolvable = Não foi possível abrir o local de "{$name}" ({ $count ->
    [one] { $count } item não resolvido
   *[other] { $count } itens não resolvidos
}). Verifique a conexão ou o estado de entrada
error-source-recycle-bin-items = Itens da Lixeira não podem ser usados nesta operação. Restaure-os primeiro
error-source-rows-not-filesystem = "{$name}" não é um local de sistema de arquivos e não pode ser usado ({ $count ->
    [one] { $count } item
   *[other] { $count } itens
})
error-transfer-as-single-only = Copiar como / Mover como funcionam com exatamente um item selecionado
error-filtered-transfer-no-match = Nenhum item selecionado corresponde ao filtro salvo
error-filtered-transfer-unreadable-token = Este filtro salvo tem uma condição cujo valor não pode ser lido: { $tokens }. Corrija-a em Configurações > Filtro > Predefinições e tente novamente
error-filtered-transfer-no-condition = Este filtro salvo não tem condição para restringir o alvo
error-filtered-transfer-unsupported-token = Este filtro salvo usa { $tokens }, que não pode ser usado para restringir esta operação. Remova-o da condição e tente novamente
error-exclude-pattern-path = Este padrão não pode conter separador de caminho (use apenas um nome): { $pattern }
error-excluded-transfer-all-excluded = Todos os itens selecionados correspondem ao padrão de exclusão, então nada foi transferido
error-filtered-delete-unsupported-location = A exclusão filtrada não está disponível na Lixeira nem na lista de fixados
error-lift-folders-only = Elevar conteúdo da pasta funciona somente em pastas
error-lift-scattered = Itens de pastas diferentes não podem ser elevados juntos
confirm-transfer-copy-title = Confirmar cópia
confirm-transfer-move-title = Confirmar movimentação
confirm-transfer-copy-one = Copiar "{ $name }" para "{ $dest }"?
confirm-transfer-move-one = Mover "{ $name }" para "{ $dest }"?
confirm-transfer-copy = { $count ->
    [one] Copiar { $count } item para "{ $dest }"?
   *[other] Copiar { $count } itens para "{ $dest }"?
}
confirm-transfer-move = { $count ->
    [one] Mover { $count } item para "{ $dest }"?
   *[other] Mover { $count } itens para "{ $dest }"?
}
confirm-transfer-mask-note = Dentro das pastas, somente arquivos que correspondem à máscara "{$mask}" são incluídos. Arquivos que não correspondem e pastas sem arquivos correspondentes não são transferidos.
confirm-lift-title = Confirmar elevação
confirm-lift-one = Mover o conteúdo de "{ $name }" para "{ $dest }" e excluir a pasta esvaziada?
confirm-lift = { $count ->
    [one] Mover o conteúdo de { $count } pasta para "{ $dest }" e excluir a pasta esvaziada?
   *[other] Mover o conteúdo de { $count } pastas para "{ $dest }" e excluir as pastas esvaziadas?
}
confirm-duplicate-title = Confirmar duplicação
confirm-duplicate = { $count ->
    [one] Duplicar { $count } item?
   *[other] Duplicar { $count } itens?
}
cmd-file-open = Abrir
cmd-file-properties = Alterar atributos
cmd-file-new-window = Nova janela
cmd-file-exit = Sair
cmd-edit-copy = Copiar
cmd-edit-move = Mover
cmd-edit-copy-keep-folders = Copiar mantendo pastas
cmd-edit-move-keep-folders = Mover mantendo pastas
cmd-edit-copy-flatten = Copiar achatando pastas
cmd-edit-move-flatten = Mover achatando pastas
cmd-edit-copy-as = Copiar como
cmd-edit-move-as = Mover como
cmd-edit-copy-filtered = Copiar filtrados
cmd-edit-move-filtered = Mover filtrados
cmd-edit-copy-excluding = Copiar deixando padrões de fora
cmd-edit-move-excluding = Mover deixando padrões de fora
cmd-edit-delete-filtered = Excluir com filtro salvo
cmd-edit-lift-contents = Elevar conteúdo da pasta
cmd-clipboard-copy = Copiar para a área de transferência
cmd-clipboard-cut = Recortar para a área de transferência
cmd-copy-path = Copiar caminho completo
cmd-copy-name = Copiar nome
cmd-copy-parent-path = Copiar caminho da pasta
cmd-copy-path-quoted = Copiar caminho completo entre aspas
cmd-copy-path-forward-slash = Copiar com barras normais
cmd-copy-path-double-backslash = Copiar com barras invertidas duplas
cmd-copy-path-extended = Copiar forma de caminho longo
cmd-copy-path-short = Copiar forma curta 8.3
cmd-copy-dir-tree = Copiar estrutura de pastas (caminhos relativos)
cmd-clipboard-paste = Colar da área de transferência
cmd-paste-into-folder = Colar na pasta selecionada
cmd-clipboard-paste-history = Colar do histórico da área de transferência
cmd-edit-delete = Excluir
cmd-edit-delete-permanent = Excluir permanentemente
cmd-edit-rename = Renomear
cmd-batch-rename = Renomeação em lote
cmd-create-shortcut = Criar atalho
cmd-bulk-create = Criar vários arquivos
cmd-create-link = Criar link
cmd-edit-restore = Restaurar
cmd-edit-restore-all = Restaurar tudo
cmd-edit-empty-recycle-bin = Esvaziar Lixeira
cmd-go-recycle-bin = Abrir Lixeira
cmd-go-virtual-trash = Abrir Lixeira virtual
cmd-edit-undo = Desfazer
cmd-edit-redo = Refazer
cmd-edit-undo-history = Histórico de desfazer
cmd-dir-new = Nova pasta
cmd-dir-new-with-selection = Mover seleção para nova pasta
cmd-register-folder = Alternar favorito
cmd-show-registered-folders = Favoritos
cmd-file-new = Novo arquivo
cmd-file-edit = Editar
cmd-file-info = Propriedades
cmd-file-duplicate = Duplicar
cmd-file-execute = Executar
cmd-file-view = Abrir no visualizador
cmd-file-compress = Compactar
cmd-file-extract = Extrair
cmd-file-split = Dividir arquivo
cmd-file-join = Unir arquivos
cmd-file-timestamp = Alterar data e hora
cmd-file-unblock = Desbloquear
cmd-pin-folder = Alternar pasta fixada
cmd-transfer-registered-copy = Copiar para pasta favorita
cmd-transfer-registered-move = Mover para pasta favorita
cmd-transfer-cascade-copy = Copiar para pasta dentro de um favorito
cmd-transfer-cascade-move = Mover para pasta dentro de um favorito
cmd-view-refresh = Atualizar
cmd-view-auto-update = Pausar atualização automática
cmd-view-nav-sync = Sincronização de navegação (os painéis se seguem)
cmd-view-tree = Mostrar/ocultar árvore de pastas
cmd-tree-reveal-current = Expandir árvore até a pasta atual
cmd-tree-collapse-all = Recolher todos os nós da árvore
cmd-tree-collapse-others = Recolher árvore, exceto a pasta atual
cmd-tree-filter = Filtrar árvore
cmd-tree-lock = Bloquear árvore (selecionar não abre a pasta)
cmd-view-toolbar = Mostrar/ocultar barra de ferramentas
cmd-view-status-bar = Mostrar/ocultar barra de status
cmd-view-folder-bar = Mostrar/ocultar barra de pastas
cmd-view-grid = Alternar exibição em grade/detalhes
cmd-view-icon-size-medium = Ícones médios (96px)
cmd-view-icon-size-large = Ícones grandes (144px)
cmd-view-icon-size-extra-large = Ícones extra grandes (192px)
cmd-view-sort-name = Classificar por nome
cmd-view-sort-size = Classificar por tamanho
cmd-view-sort-modified = Classificar por data de modificação
cmd-view-sort-created = Classificar por data de criação
cmd-view-sort-type = Classificar por tipo
cmd-view-sort-date-taken = Classificar por data da foto
cmd-view-sort-dimensions = Classificar por dimensões
cmd-view-sort-title = Classificar por título
cmd-view-sort-artist = Classificar por artista
cmd-view-sort-album = Classificar por álbum
cmd-view-sort-pages = Classificar por número de páginas
cmd-view-sort-ascending = Classificar em ordem crescente
cmd-view-sort-descending = Classificar em ordem decrescente
cmd-view-sort-next-role = Próxima chave de classificação
cmd-view-sort-prev-role = Chave de classificação anterior
cmd-view-sort-menu = Escolher ordem de classificação
cmd-view-group-menu = Escolher agrupamento
cmd-view-sort-then-name = Depois classificar por nome
cmd-view-sort-then-size = Depois classificar por tamanho
cmd-view-sort-then-modified = Depois classificar por data de modificação
cmd-view-sort-then-created = Depois classificar por data de criação
cmd-view-sort-then-type = Depois classificar por tipo
cmd-view-sort-then-date-taken = Depois classificar por data da foto
cmd-view-sort-then-dimensions = Depois classificar por dimensões
cmd-view-sort-then-title = Depois classificar por título
cmd-view-sort-then-artist = Depois classificar por artista
cmd-view-sort-then-album = Depois classificar por álbum
cmd-view-sort-then-pages = Depois classificar por número de páginas
cmd-view-sort-clear-secondary = Limpar chaves de classificação secundárias
sort-menu-then = Depois classificar por
sort-menu-metadata = Metadados
cmd-view-group-none = Sem agrupamento
cmd-view-group-name = Agrupar por nome
cmd-view-group-type = Agrupar por tipo
cmd-view-group-modified = Agrupar por data de modificação
cmd-view-group-created = Agrupar por data de criação
cmd-view-group-size = Agrupar por tamanho
cmd-view-group-date-taken = Agrupar por data da foto
cmd-view-group-dimensions = Agrupar por dimensões
cmd-view-group-title = Agrupar por título
cmd-view-group-artist = Agrupar por artista
cmd-view-group-album = Agrupar por álbum
cmd-view-group-pages = Agrupar por páginas
cmd-view-show-hidden = Mostrar/ocultar arquivos ocultos
cmd-view-flatten-subfolders = Incluir subpastas
cmd-view-suspend-global-hide = Suspender padrões sempre ocultos
cmd-filter-preset = Filtrar por predefinição
cmd-toggle-held-filter = Alternar filtro retido
cmd-toggle-held-filter-scope = Alternar aplicação do filtro retido às operações
cmd-view-preview = Mostrar/ocultar painel de visualização
cmd-view-info-pane = Mostrar/ocultar painel de detalhes
cmd-view-preview-window = Mostrar/ocultar visualização em janela separada
cmd-view-preview-window-topmost = Alternar janela de visualização sempre no topo
cmd-view-switch-side-pane-tab = Alternar guia do painel lateral (Detalhes / Visualização)
cmd-preview-encoding = Escolher codificação do texto da visualização
cmd-preview-load-full = Carregar todo o texto da visualização
cmd-preview-load-excluded = Carregar na visualização o arquivo deixado de fora
cmd-preview-rotate-left = Girar a imagem da visualização à esquerda
cmd-preview-rotate-right = Girar a imagem da visualização à direita
cmd-preview-flip-horizontal = Inverter a imagem da visualização horizontalmente
cmd-preview-flip-vertical = Inverter a imagem da visualização verticalmente
cmd-preview-zoom-actual = Mostrar a imagem da visualização em tamanho real
cmd-preview-zoom-fit = Ajustar a imagem da visualização ao painel
cmd-preview-copy-image = Copiar a imagem da visualização
cmd-preview-copy-text = Copiar a seleção da visualização
cmd-preview-next = Visualizar o próximo arquivo
cmd-preview-prev = Visualizar o arquivo anterior
cmd-preview-slideshow = Iniciar ou parar a apresentação de slides
cmd-archive-encoding = Escolher codificação dos nomes de arquivo no arquivo compactado
cmd-archive-password = Inserir senha do arquivo compactado
cmd-view-reset-props = Redefinir configurações de exibição desta pasta
placeholder-loading = Carregando…
placeholder-empty-folder = Esta pasta está vazia
placeholder-no-filter-match = Nenhum item corresponde ao filtro
placeholder-filter-awaiting-metadata = Lendo metadados…
placeholder-no-search-results = Nenhum item corresponde à pesquisa
placeholder-no-device-storage = Nenhum armazenamento encontrado no dispositivo. Se o dispositivo estiver bloqueado, desbloqueie-o; se ele perguntar para que usar o USB, escolha "Transferência de arquivos". Depois recarregue com "Atualizar" (F5 por padrão)
placeholder-no-network-hosts = Nenhum computador encontrado na rede. A descoberta de rede pode estar desativada. Digite \\nomedoservidor na barra de endereços para abrir um servidor diretamente
placeholder-listing-error = Não foi possível listar esta pasta: { $reason }
preview-loading = Carregando…
preview-excluded = Este arquivo corresponde a um padrão de exclusão, por isso não é carregado automaticamente. Clique com o botão direito e escolha "Carregar este arquivo" para exibi-lo.
preview-truncated = …(truncado — clique com o botão direito e escolha “Carregar todo o texto” para ver o restante)
preview-truncated-full = …(truncado — este arquivo é grande demais para ser exibido além deste ponto na visualização; abra-o no visualizador (V) para ver o texto inteiro)
preview-meta-unsupported = Este formato não pode ser visualizado
preview-meta-too-large = Arquivo grande demais para visualizar
preview-meta-failed = Não foi possível gerar uma visualização
preview-meta-handler-unresponsive = O programa que visualiza este tipo de arquivo parou de responder, por isso a visualização foi abandonada
preview-meta-archive-password-required = "{$name}" está protegido por senha. Digite a senha em Exibir › Arquivo compactado › "Inserir senha do arquivo compactado" para lê-lo
preview-meta-archive-password-incorrect = A senha armazenada para "{$name}" está incorreta. Digite-a novamente em Exibir › Arquivo compactado › "Inserir senha do arquivo compactado"
preview-find-placeholder = Localizar no texto
preview-find-no-matches = Nenhuma correspondência
preview-details-type = Tipo
preview-details-size = Tamanho
preview-details-modified = Modificado
preview-details-attributes = Atributos
preview-details-encoding = Codificação
preview-encoding-auto = Detecção automática ({ $encoding })
archive-encoding-target = Nomes de arquivo em { $name }
archive-encoding-default = Padrão ({ $code_page })
archive-encoding-default-short = Padrão
preview-attr-readonly = Somente leitura
preview-attr-hidden = Oculto
preview-attr-system = Sistema
preview-attr-none = —
preview-multi =
    { $count ->
        [one] {$count} item selecionado · {$size} no total
       *[other] {$count} itens selecionados · {$size} no total
    }
preview-folder-items =
    { $count ->
        [one] {$count} item
       *[other] {$count} itens
    }
info-tab-details = Detalhes
info-tab-preview = Visualização
info-title-multi =
    { $count ->
        [one] {$count} item selecionado
       *[other] {$count} itens selecionados
    }
info-row-location = Local
info-row-created = Criado
info-row-count = Itens
info-row-total-size = Tamanho total
info-row-tags = Etiquetas
info-row-link-type = Tipo de link
info-row-link-target = Destino do link
info-row-link-state = Status do link
info-row-hard-links = Links físicos
info-row-other-names = Outros nomes
info-link-symbolic = Link simbólico
info-link-junction = Junção
info-link-target-missing = Destino não encontrado
info-link-target-unchecked = Não foi possível verificar o destino
info-row-streams = Fluxos alternativos
info-stream-value = {$name} ({$size})
info-other-names-more = mais {$count}
info-tags-none = Sem etiquetas
info-tag-add = +
cmd-search = Pesquisar
cmd-settings-open = Configurações
cmd-settings-export = Exportar configurações
cmd-settings-import = Importar configurações
cmd-window-center = Centralizar janela
cmd-notifications = Histórico de notificações
cmd-job-list = Lista de tarefas
cmd-operation-log = Log de operações
cmd-smb-connect = Conectar SMB
cmd-smb-connections = Conexões SMB
cmd-sftp-connect = Conectar SFTP
cmd-ftp-connect = Conectar FTP
cmd-webdav-connect = Conectar WebDAV
cmd-s3-connect = Conectar S3
cmd-seafile-connect = Conectar Seafile
cmd-mega-connect = Conectar MEGA
cmd-m365-login = Entrar no Microsoft 365
cmd-m365-logout = Sair do Microsoft 365
cmd-onedrive-login = Entrar no OneDrive
cmd-onedrive-logout = Sair do OneDrive
cmd-google-drive-login = Entrar no Google Drive
cmd-google-drive-logout = Sair do Google Drive
cmd-dropbox-login = Entrar no Dropbox
cmd-dropbox-logout = Sair do Dropbox
cmd-box-login = Entrar no Box
cmd-box-logout = Sair do Box
cmd-pcloud-login = Entrar no pCloud
cmd-pcloud-logout = Sair do pCloud
cmd-cloud-manage = Gerenciar conexões de nuvem
cmd-connection-manage = Gerenciar conexões
cmd-nav-up = Para cima
cmd-nav-back = Voltar
cmd-nav-forward = Avançar
cmd-nav-history-list = Lista de histórico
cmd-nav-go-to-place = Ir para o lugar
cmd-nav-prev-drive = Unidade anterior
cmd-nav-next-drive = Próxima unidade
cmd-edit-select-all = Selecionar tudo
cmd-mark-pattern = Marcar por padrão de nome
cmd-mark-pattern-preset = Marcar por predefinição
cmd-mark-pattern-toggle = Alternar última marca por padrão de nome
cmd-mark-invert = Inverter marcas
cmd-mark-restore = Restaurar marcas
cmd-mark-to-end = Marcar do cursor até o fim
cmd-mark-to-start = Marcar do início até o cursor
cmd-cursor-first = Mover o cursor para o primeiro item
cmd-cursor-last = Mover o cursor para o último item
cmd-extend-to-first = Estender a seleção até o primeiro item
cmd-extend-to-last = Estender a seleção até o último item
cmd-mark-range-from-last = Marcar intervalo a partir da última marca
cmd-mark-same-extension = Marcar mesma extensão
cmd-mark-same-basename = Marcar mesmo nome base
cmd-mark-copy-to-other = Copiar marcas para o outro painel
cmd-mark-copy-from-other = Copiar marcas do outro painel
cmd-compare-mark = Marcar por comparação de pastas
cmd-folder-sync = Sincronizar pastas
cmd-find-empty-folders = Localizar pastas vazias
cmd-search-saved-filter = Pesquisar com filtro salvo
cmd-folder-size = Calcular tamanho da pasta (soma do conteúdo)
cmd-folder-size-on-disk = Calcular uso em disco (tamanho alocado, links físicos contados uma vez)
cmd-file-type-summary = Resumo por tipo de arquivo (quantidade e tamanho por extensão)
cmd-export-list = Exportar lista de arquivos (CSV / TSV)
cmd-file-verify = Verificar arquivos (hashes e assinaturas digitais)
cmd-create-checksum = Criar um arquivo de soma de verificação (.sha256 / .sha1 / .md5 / .sfv)
cmd-verify-checksum = Verificar arquivos com um arquivo de soma de verificação
cmd-convert-text = Converter em lote a codificação e as quebras de linha de arquivos de texto (com backup .bak)
cmd-rotate-image-left = Girar arquivo de imagem à esquerda
cmd-rotate-image-right = Girar arquivo de imagem à direita
cmd-sort-similar = Organizar itens selecionados em subpastas de nome semelhante (copiar / mover)
cmd-compare-files = Comparar com ferramenta de comparação
cmd-find-duplicates = Localizar arquivos duplicados (por conteúdo)
cmd-open-terminal = Abrir terminal aqui
cmd-open-terminal-admin = Abrir terminal aqui como administrador
cmd-open-in-explorer = Abrir no Explorador de Arquivos
cmd-eject-drive = Remover com segurança a unidade atual
cmd-mount-as-drive = Montar a pasta atual como letra de unidade
cmd-unmount-drive = Desmontar a unidade atual
cmd-map-network-drive = Mapear unidade de rede
cmd-disconnect-network-drive = Desconectar a unidade de rede atual
cmd-user-commands = Comandos do usuário
cmd-tag-items = Etiquetar itens (escolha com as teclas numéricas)
cmd-clear-tags = Remover todas as etiquetas
cmd-new-temporary-tag = Agrupar em nova etiqueta temporária
cmd-pane-sync-to-other = Sincronizar o outro painel com este
cmd-pane-sync-from-other = Sincronizar este painel com o outro
cmd-pane-swap = Trocar conteúdo dos painéis
cmd-view-single-pane = Exibição de painel único
cmd-view-dual-pane = Exibição de painel duplo
cmd-pane-open-in-other = Abrir no outro painel
cmd-pane-focus-other = Focar no outro painel
cmd-pane-focus-left = Focar no painel esquerdo
cmd-pane-focus-right = Focar no painel direito
cmd-shortcuts-help = Atalhos de teclado
cmd-edit-rename-inline = Renomear (edição no local)
cmd-select-toggle = Alternar seleção (ir para o próximo item)
cmd-select-all-toggle = Marcar tudo / limpar tudo
cmd-nav-goto = Ir para o local
cmd-nav-root = Ir para a raiz da unidade
cmd-omnibar-edit = Focar na barra de endereços
cmd-tab-new = Nova guia
cmd-tab-close = Fechar guia
cmd-tab-prev = Guia anterior
cmd-tab-next = Próxima guia
cmd-tab-open-in-new-tab = Abrir em nova guia
cmd-tab-duplicate = Duplicar guia
cmd-tab-move-to-other-pane = Mover guia para o outro painel
cmd-tab-copy-to-other-pane = Copiar guia para o outro painel
cmd-tab-toggle-lock = Alternar bloqueio da guia
cmd-tab-rename = Renomear guia
cmd-tab-close-others = Fechar outras guias
cmd-tab-close-left = Fechar guias à esquerda
cmd-tab-close-right = Fechar guias à direita
cmd-tab-reopen-closed = Reabrir guia fechada
cmd-tab-set-save = Salvar conjunto de guias…
cmd-tab-set-open = Abrir conjunto de guias (substituir)…
cmd-tab-set-append = Adicionar conjunto de guias…
cmd-tab-set-delete = Excluir conjunto de guias…
cmd-tab-list = Lista de guias
cmd-tab-move-left = Mover guia para a esquerda
cmd-tab-move-right = Mover guia para a direita
cmd-tab-select-1 = Selecionar 1ª guia
cmd-tab-select-2 = Selecionar 2ª guia
cmd-tab-select-3 = Selecionar 3ª guia
cmd-tab-select-4 = Selecionar 4ª guia
cmd-tab-select-5 = Selecionar 5ª guia
cmd-tab-select-6 = Selecionar 6ª guia
cmd-tab-select-7 = Selecionar 7ª guia
cmd-tab-select-8 = Selecionar 8ª guia
cmd-tab-select-last = Selecionar última guia
cmd-tree-info = Informações da pasta
cmd-tree-attributes = Alterar atributos da pasta
cmd-tree-timestamp = Alterar data e hora da pasta
cmd-overflow = Mais comandos
folder-bar-overflow = Mais favoritos
drop-desc-move = Mover para %1
drop-desc-copy = Copiar para %1
drop-desc-link = Criar atalho em %1
drop-desc-tag = Adicionar etiqueta "%1"
drop-desc-reorder = Reordenar aqui
folder-bar-empty-hint = Nenhum favorito. As pastas favoritas aparecem aqui.
shortcut-help-title = Atalhos de teclado
shortcut-help-column-keys = Tecla
shortcut-help-column-action = Ação
shortcut-help-hint = As atribuições de teclas podem ser alteradas na seção [keybindings] do config.toml.
shortcut-entry-note = {$description} ({$note})
shortcut-user-command = Comando do usuário: {$alias}
shortcut-category-navigation = Navegação
shortcut-category-file-ops = Operações com arquivos
shortcut-category-selection = Seleção e marcação
shortcut-category-view = Exibir
shortcut-category-tab = Guias
shortcut-category-misc = Outros
shortcut-scope-list = quando a lista tem o foco
shortcut-scope-tree = quando a árvore tem o foco
shortcut-scope-address-bar = ao digitar na barra de endereços
shortcut-scope-list-group = quando a lista está agrupada
shortcut-scope-preview = quando a visualização tem o foco
shortcut-scope-preview-find = ao digitar na barra de localização da visualização
shortcut-scope-preview-image = quando a visualização mostra uma imagem
shortcut-special-group-collapse = Recolher o grupo (o foco vai para o cabeçalho dele)
shortcut-special-group-expand = Expandir o grupo (o foco vai para o primeiro item dele)
shortcut-special-open = Abrir (entrar em pastas, executar arquivos)
shortcut-special-parent = Ir para a pasta pai
shortcut-special-cycle-focus = Alternar o foco
shortcut-special-tree-move = Ir para o nó acima ou abaixo
shortcut-special-tree-expand = Expandir a pasta / ir para uma pasta filha
shortcut-special-tree-collapse = Recolher a pasta / ir para a pasta pai
shortcut-special-preview-find = Localizar no texto da visualização
shortcut-special-preview-find-step = Ir para a próxima / anterior correspondência
shortcut-special-preview-rotate = Girar a imagem 90° à esquerda / à direita
shortcut-special-filter = Filtro rápido (restringe a listagem atual; filtra a árvore quando ela tem o foco)
shortcut-special-filter-hold = Reter o filtro rápido entre pastas (Shift+Enter ao digitar)
shortcut-special-search = Modo de pesquisa (ir para os resultados de search://)
shortcut-special-palette = Paleta de comandos
shortcut-special-incremental-search = Pesquisa incremental (a mesma letra salta para a próxima correspondência)
shortcut-special-incremental-search-back = Pesquisa incremental para trás
shortcut-special-isearch-move = Correspondência anterior / próxima
shortcut-special-isearch-mark-all = Marcar todos os itens correspondentes
shortcut-special-isearch-match-mode = Alternar correspondência por prefixo / trecho
shortcut-special-isearch-marked-only = Alternar pesquisa somente em itens marcados
shortcut-scope-isearch = durante a pesquisa incremental
shortcut-special-exit-confirm = Mostrar a caixa de diálogo de confirmação de saída
shortcut-special-word-delete = Excluir o segmento anterior do caminho
about-title = Sobre
about-version = Versão {$version}
about-build = Compilação {$profile} ({$arch})
about-repository = Repositório: {$url}
about-license = Licença: {$license}
about-open-repository = Abrir repositório
status-m365-connected = Microsoft 365: {$user}
status-m365-connected-anonymous = Microsoft 365: conectado
status-reauth-required = Nova autenticação necessária
file-type-dir = Pasta de arquivos
file-type-file = Arquivo {$ext}
file-type-file-generic = Arquivo
file-date-unknown = ----
group-header-count = ({$count})
group-name-digits = 0-9
group-name-symbols = Símbolos
group-name-other = Outros
group-date-today = Hoje
group-date-yesterday = Ontem
group-date-this-week = Esta semana
group-date-last-week = Semana passada
group-date-this-month = Este mês
group-date-this-year = Este ano
group-date-older = Mais antigos
group-date-unknown = Data desconhecida
group-size-empty = 0 bytes
group-size-small = Pequeno (menos de 1 MB)
group-size-medium = Médio (menos de 128 MB)
group-size-large = Grande (menos de 1 GB)
group-size-huge = Enorme (1 GB ou mais)
group-metadata-none = Sem valor
group-dimensions-small = Pequeno (até VGA)
group-dimensions-medium = Médio (até Full HD)
group-dimensions-large = Grande (até 4K)
group-dimensions-huge = Enorme (acima de 4K)
group-pages-one = 1 página
group-pages-few = 2–10 páginas
group-pages-many = 11–100 páginas
group-pages-lots = 101 ou mais páginas
op-duplicate-title = Duplicar
op-duplicate-count-label = Cópias
op-apply-viewprops-title = Aplicar configurações de exibição
op-find-duplicates-title = Localizar duplicatas
op-filtered-delete-scan-title = Verificando arquivos para exclusão com filtro
op-copy-title = Copiar para...
op-move-title = Mover para...
op-compare-content-title = Comparando conteúdos
op-fetch-for-diff-title = Obtendo arquivos para a ferramenta de comparação
op-fetch-for-edit-title = Obtendo um arquivo para edição
op-fetch-for-open-title = Obtendo um arquivo para abrir
op-edit-write-back-title = Carregando um arquivo editado
op-resolve-shortcut-title = Abrir atalho
dialog-property-title = Alterar atributos: {$filename}
dialog-property-readonly = Somente leitura
dialog-property-hidden = Oculto
dialog-property-system = Sistema
dialog-property-archive = Arquivo
dialog-property-not-indexed = Sem indexação de conteúdo
dialog-property-compressed = Compactado
dialog-property-encrypted = Criptografado
common-ok = OK
common-cancel = Cancelar
common-close = Fechar
dialog-compare-title = Marcar por comparação de pastas
dialog-compare-other-pane = Outro painel: {$path}
dialog-compare-missing = Itens ausentes no outro painel
dialog-compare-newer = Itens mais recentes que no outro painel
dialog-compare-size-differs = Itens com tamanho diferente
dialog-compare-exists = Itens que também existem no outro painel
dialog-compare-same-name-size = Arquivos com o mesmo nome e tamanho
dialog-compare-content-equal = Arquivos com conteúdo idêntico (lê os arquivos)
dialog-timestamp-title = Alterar data e hora
dialog-timestamp-created = Alterar data de criação
dialog-timestamp-modified = Alterar modificação
dialog-timestamp-accessed = Alterar data de acesso
dialog-timestamp-mode-absolute = Definir como
dialog-timestamp-mode-relative = Ajustar em
dialog-timestamp-shift-hint = A:M:D H:M:S, ou H:M:S só para a hora. Cada grupo tem seu próprio sinal. Exemplo: -0:0:1 -1:0:0 = 1 dia e 1 hora antes
dialog-timestamp-shift-invalid = O valor do ajuste não está em um formato legível. Escreva A:M:D H:M:S, com três números separados por : em cada grupo.
dialog-timestamp-unrepresentable = Não é possível definir esta data e hora. Ela é anterior a 1601-01-01 00:00 UTC ou não existe neste fuso horário por causa de uma mudança de horário de verão.
dialog-attr-target-multiple =
    { $count ->
        [one] {$count} item
       *[other] {$count} itens
    }
dialog-tags-title = Gerenciar etiquetas
dialog-tags-label-name = Nome
dialog-tags-label-color = Cor
dialog-tags-temporary = Temporária (descartada ao sair)
dialog-tags-btn-add = Adicionar
dialog-tags-btn-update = Atualizar
dialog-tags-btn-delete = Excluir
dialog-tags-btn-close = Fechar
dialog-tags-delete-confirm-title = Excluir etiqueta
dialog-tags-delete-confirm =
    Excluir a etiqueta "{ $name }". Ela será removida de { $count ->
        [one] { $count } item
       *[other] { $count } itens
    }. Continuar?
dialog-tags-confirm-demote-title = Tornar etiqueta temporária
dialog-tags-confirm-demote =
    Tornar "{ $name }" temporária interrompe o salvamento dela e de { $count ->
        [one] { $count } atribuição
       *[other] { $count } atribuições
    }; serão descartadas quando o aplicativo for fechado. Continuar?
dialog-tags-sweep-confirm-title = Limpar atribuições ausentes
dialog-tags-sweep-confirm =
    { $count ->
        [one] { $count } atribuição aponta
       *[other] { $count } atribuições apontam
    } para itens que não existem mais. Serão removidas. Continuar?
dialog-tag-rules-title = Regras de etiquetagem automática
dialog-tag-rules-label-tag = Etiqueta a aplicar
dialog-tag-rules-label-condition = Condição (ex.: *.bak size:>1MB)
dialog-tag-rules-label-under = Local (esta pasta e abaixo)
dialog-tag-rules-check-enabled = Ativar esta regra
dialog-tag-rules-hint = Use m/…/ para uma expressão regular; com * ou ? o nome deve corresponder por inteiro (use ; para vários); caso contrário, uma parte do nome. content: / empty: / tag: não podem ser usados.
dialog-tag-rules-btn-add = Adicionar
dialog-tag-rules-btn-update = Atualizar
dialog-tag-rules-btn-delete = Excluir
dialog-tag-rules-btn-close = Fechar
dialog-tag-rules-list-item = { $tag } <- { $condition }
dialog-tag-rules-list-item-disabled = { $rule } (desativada)
dialog-tag-rules-under-suffix = @{ $under }
dialog-tag-rules-need-a-tag = Crie primeiro uma etiqueta (Gerenciar etiquetas...).
dialog-tag-rules-needs-a-condition = Nem uma condição nem um local foram definidos. Assim, esta regra corresponderia a todos os itens.
dialog-tag-rules-dropped-tokens = Estas condições não podem ser usadas em uma regra de etiquetagem automática e serão removidas: { $tokens }. (Condições que precisam ler o conteúdo dos arquivos ou percorrer subpastas, condições que se referem às próprias etiquetas e condições que definem o escopo da pesquisa (in: / exclude:) não estão disponíveis.)
tag-color-red = Vermelho
tag-color-orange = Laranja
tag-color-yellow = Amarelo
tag-color-green = Verde
tag-color-blue = Azul
tag-color-purple = Roxo
tag-color-gray = Cinza
dialog-registered-folders-title = Favoritos
dialog-registered-folders-btn-go = Ir
dialog-registered-folders-btn-move = Mover
dialog-registered-folders-btn-copy = Copiar
dialog-registered-folders-btn-delete = Excluir
dialog-registered-folders-btn-up = ↑
dialog-registered-folders-btn-down = ↓
dialog-registered-folders-btn-close = Fechar
dialog-registered-folders-btn-cascade = Procurar na árvore…
toolbar-up = Acima
toolbar-copy = Copiar
toolbar-move = Mover
toolbar-delete = Excluir
toolbar-rename = Renomear
toolbar-mkdir = Nova pasta
toolbar-unpack = Extrair
op-run-title = Executar
op-compress-title = Compactar
op-compress-format-label = Formato
op-compress-level-label = Nível
op-compress-level-store = Armazenar (sem compactação)
op-compress-level-fastest = Mais rápido
op-compress-level-fast = Rápido
op-compress-level-normal = Normal
op-compress-level-good = Bom
op-compress-level-best = Melhor
op-compress-password-label = Senha
op-compress-separate = Criar um arquivo compactado separado para cada item selecionado (com o nome de cada item)
op-extract-title = Extrair
op-create-dir-move-selection = Mover os itens selecionados para ela
op-create-dir-enter-created = Abrir a nova pasta após criá-la
op-extract-skip-single-root = Ignorar a pasta superior se o arquivo compactado contiver apenas uma
op-transfer-conflict-label = Conflito
op-transfer-conflict-ask = Perguntar
op-transfer-conflict-overwrite = Substituir
op-transfer-conflict-skip = Ignorar
op-transfer-conflict-keep-both = Manter ambos
op-transfer-conflict-newer = Manter o mais recente
op-transfer-verify = Verificar após copiar(&V)
op-transfer-verify-move = Verificar antes de excluir a origem(&V)
op-transfer-as-name-label = Nome
op-link-mode-label = Tipo
op-link-mode-symbolic = Link simbólico
op-link-mode-hard = Link físico / Junção
op-link-relative = Armazenar o destino como caminho relativo (somente links simbólicos)
op-rename-assist-button = Assistente(&A)...
op-rename-assist-date = Inserir a data de hoje
op-rename-assist-datetime = Inserir a data e a hora atuais
op-rename-assist-paste-whole = Colar o nome original (completo)
op-rename-assist-paste-stem = Colar o nome original (sem extensão)
op-rename-assist-paste-ext = Colar o nome original (somente extensão)
op-rename-assist-strip-copy = Remover sufixos "Cópia" / (2)
op-rename-assist-strip-leading-digits = Remover dígitos iniciais
op-rename-assist-strip-trailing-digits = Remover dígitos finais
archive-password-title = Inserir senha
archive-password-prompt = "{$name}" está protegido por senha.
archive-password-retry-prompt = Senha incorreta. Digite novamente a senha de "{$name}".
archive-password-entry-prompt = Digite a senha de "{$name}".
archive-password-label = Senha
dialog-exclude-title-copy = Copiar deixando padrões de fora
dialog-exclude-title-move = Mover deixando padrões de fora
dialog-exclude-label = Padrões de exclusão
dialog-exclude-hint = Separe vários padrões com ;. Os padrões são comparados ao nome com curingas; acrescente / no fim para valer só para pastas (exemplo: *.tmp;node_modules/).
op-split-title = Dividir arquivo
op-split-size-label = Tamanho
split-size-note-floppy = Disquete
split-size-note-mail = Anexo de e-mail
split-size-note-cd = CD-R
split-size-note-fat32 = Limite do FAT32
op-join-title = Unir arquivos
op-restore-title = Restaurar
op-discard-virtual-trash-title = Excluir permanentemente da Lixeira virtual
op-create-file = Criar arquivo
op-create-from-template = Criar a partir de modelo
op-create-files-from-template = Criar arquivos a partir de modelo
shellnew-generic-type = Arquivo {$ext}
shellnew-item-name = Novo {$kind}
op-change-attributes = Alterar atributos
op-update-timestamps = Alterar data e hora
op-unblock = Desbloquear
error-io = Ocorreu um erro de E/S: {$message}
error-io-title = Erro de E/S
error-permission-denied = Permissão negada: {$message}
error-permission-denied-title = Permissão negada
error-path-not-found = Caminho não encontrado: {$message}
error-path-not-found-title = Caminho não encontrado
error-already-exists = Já existe: {$message}
error-already-exists-title = Já existe
error-server-renamed = {$requested}: o nome acabou de ser usado, então o servidor nomeou o item como {$actual}. Ele permanece no servidor com esse nome.
error-server-renamed-title = Nomeado de outra forma pelo servidor
error-invalid-path = Caminho inválido: {$message}
error-invalid-path-title = Caminho inválido
error-unsupported-scheme = Este esquema não é compatível: {$scheme}
error-unsupported-url = Não é possível abrir esta URL: {$url}
error-sharing-link-not-in-account = Este link compartilhado aponta para um item que não está no seu Dropbox. Somente links criados por você podem ser abertos: {$url}
error-sharing-link-no-children = Itens dentro de um link compartilhado não podem ser endereçados pelo nome. Abra primeiro o link compartilhado e escolha o item na lista: {$name}
error-volume-label-not-found = Nenhuma unidade com o rótulo de volume "{$label}" foi encontrada.
error-volume-label-ambiguous = Várias unidades têm o rótulo de volume "{$label}" ({$roots}).
error-alias-subpath-unsupported = O destino do alias "{$alias}" não aceita subcaminho.
error-location-alias-not-found = Nenhum alias de pasta chamado "{$alias}" foi encontrado.
error-location-alias-not-found-root-hint = Nenhum alias de pasta chamado "{$alias}" foi encontrado. Para apontar para a raiz da unidade, comece o caminho com "\".
error-operation-cancelled = Operação cancelada.
error-authentication = Erro de autenticação: {$message}
error-authentication-cancelled = Autenticação cancelada.
error-unauthorized = Seu login não é mais válido. Entre novamente.
error-scope-insufficient = Permissões (escopos) insuficientes para {$service}. Saia e entre novamente, concedendo todas as permissões solicitadas.
error-filesystem-retired = {$endpoint} foi desconectado ou removido. Reconecte para continuar.
error-credentials-not-configured = As credenciais de {$service} (client_id / client_secret) não estão registradas. Registre-as em "{$service}" na caixa de diálogo Configurações.
error-credentials-not-configured-dropbox = Nenhuma chave de app do Dropbox (client_id) está registrada. Defina a chave de um app criado no Dropbox App Console como dropbox.client_id em "Avançado › Todas as opções" na caixa de diálogo Configurações (ou como [dropbox] client_id em config.toml) e reinicie o NextFiler.
error-device-not-connected = O dispositivo {$name} não está conectado. Conecte-o com um cabo USB e escolha "Transferência de arquivos" no dispositivo.
error-no-media-in-drive = Não há disco na unidade {$name}. Insira um disco e tente novamente.
error-device-busy = O dispositivo {$name} está ocupado com outra transferência e não pode ser lido agora. Tente novamente depois que a transferência terminar.
error-device-unresponsive = O dispositivo {$name} não está respondendo. Se outro app o estiver mantendo aberto, feche esse app e tente novamente. Se ainda não for possível abri-lo, desbloqueie o dispositivo e, se ele permitir escolher o uso do USB, mude de "Transferência de arquivos" para outra opção e depois volte para "Transferência de arquivos". Se não permitir ou isso não resolver, reconecte o cabo USB.
error-device-storage-unavailable = O armazenamento do dispositivo {$name} não está visível. Desbloqueie o dispositivo e, se ele perguntar para que usar o USB, escolha "Transferência de arquivos".
error-connection-not-registered = Você ainda não está conectado a {$endpoint} (a conexão ou as credenciais podem não estar salvas). Conecte-se a ele pelo menu Rede.
error-connection-ambiguous = Conexões salvas para {$endpoint}: {$count}. Inclua o nome de usuário (o ID da chave de acesso no S3) no endereço para escolher uma.
cloud-google-drive-credentials-title = Credenciais do Google Drive
cloud-box-credentials-title = Credenciais do Box
cloud-dropbox-credentials-title = Credenciais do Dropbox
auth-dialog-title = Entrar no {$service}
auth-dialog-message = Conclua a autenticação no navegador
auth-dialog-description = Uma página de login do {$service} será aberta no navegador padrão. Não feche esta janela até que a autenticação seja concluída.
auth-callback-success-title = Autenticação concluída
auth-callback-success-message = Você pode voltar ao NextFiler.
auth-callback-denied-title = Autenticação cancelada
auth-callback-denied-message = Você não está conectado. Você pode voltar ao NextFiler.
auth-callback-failed-title = Não foi possível concluir a autenticação
auth-callback-failed-message = Você não está conectado. Volte ao NextFiler e tente novamente.
auth-callback-close-hint = Você pode fechar esta guia manualmente.
menu-network = Rede(&N)
menu-microsoft365-login = Entrar no Microsoft 365(&M)
menu-microsoft365-logout = Sair do Microsoft 365(&M)
menu-onedrive-personal-login = Entrar no OneDrive (Pessoal)(&P)
menu-onedrive-personal-logout = Sair do OneDrive (Pessoal)(&P)
menu-google-drive-login = Entrar no Google Drive(&G)
menu-google-drive-logout = Sair do Google Drive(&G)
menu-dropbox-login = Entrar no Dropbox(&D)
menu-dropbox-logout = Sair do Dropbox(&D)
menu-box-login = Entrar no Box(&B)
menu-box-logout = Sair do Box(&B)
menu-pcloud-login = Entrar no pCloud(&L)
menu-pcloud-logout = Sair do pCloud(&L)
error-archive = Erro de arquivo compactado: {$message}
archive-nested-too-large = O arquivo compactado aninhado é grande demais para abrir (limite de {$limit} MB): {$name}
error-archive-entry-too-large = A entrada do arquivo compactado excede o limite de leitura: {$name}
error-archive-format-unsupported = A extração não é compatível com este formato de arquivo compactado: {$name}. Abra o arquivo compactado para navegar por ele e copie o conteúdo para fora.
error-archive-password-required = Este arquivo compactado está protegido por senha: {$name}
error-archive-password-incorrect = Senha incorreta: {$name}
error-archive-integrity-failed = Não foi possível restaurar o conteúdo do arquivo compactado; ele pode estar danificado: {$name}
error-archive-password-unsupported-format = Este formato não aceita senhas: {$format}
error-split-too-many-parts = O tamanho de parte {$size} criaria arquivos demais. Especifique um tamanho maior (por exemplo, 10MB).
error-split-parts-missing = Falta uma parte da sequência: {$name}
error-split-parts-ambiguous = Mais de uma parte tem este nome, então não está claro qual ler: {$name}
error-config = Erro de configuração: {$message}
error-sharepoint = Ocorreu um erro do SharePoint: {$message}
error-onedrive = Ocorreu um erro do OneDrive: {$message}
error-google-drive = Ocorreu um erro do Google Drive: {$message}
error-google-drive-not-downloadable = Este item não tem conteúdo binário para baixar. Formatos que o Drive não consegue exportar, como Google Forms e Sites, existem apenas dentro do Drive e não podem ser retirados dele. Abra o item no navegador.
error-google-drive-not-downloadable-named = "{$name}" não tem conteúdo binário para baixar. Formatos que o Drive não consegue exportar, como Google Forms e Sites, existem apenas dentro do Drive e não podem ser retirados dele. Abra o item no navegador.
error-google-drive-export-too-large = Este item é grande demais para exportar. O Drive limita a exportação de arquivos dos editores do Google Docs a 10 MB. Abra o item no navegador e baixe-o por lá.
error-google-drive-export-too-large-named = "{$name}" é grande demais para exportar. O Drive limita a exportação de arquivos dos editores do Google Docs a 10 MB. Abra o item no navegador e baixe-o por lá.
error-dropbox = Ocorreu um erro do Dropbox: {$message}
error-box = Ocorreu um erro do Box: {$message}
error-pcloud = Ocorreu um erro do pCloud: {$message}
error-mega = Ocorreu um erro do MEGA: {$message}
error-unknown = Erro desconhecido: {$message}
error-internal = Erro interno: {$message}
error-invalid-file-name = Nome de arquivo inválido: {$name}
error-untrashable-name = Estes itens não podem ser movidos para a Lixeira: {$names}
    Use Shift+Delete para excluí-los permanentemente (não é possível desfazer).
error-virtual-trash-too-large = Estes itens excedem o limite da Lixeira virtual ({$limit}) e não foram excluídos: {$names}
    Use Shift+Delete para excluí-los permanentemente (não é possível desfazer).
error-items-not-deleted = Estes itens não foram excluídos: {$names}
    Eles podem já ter sumido, ou outro app pode estar usando-os.
error-items-not-deleted-access-denied = Estes itens não foram excluídos: {$names}
    Acesso negado. Em locais que exigem permissão de administrador, escolha Continuar no aviso do Windows para excluí-los.
error-write-access-denied = O acesso a {$path} foi negado.
    Em locais que exigem permissão de administrador, o NextFiler não pode executar esta operação com elevação. Use outro meio que possa ser executado com permissão de administrador.
error-items-not-deleted-in-use = Estes itens não foram excluídos: {$names}
    Eles estão abertos em:
    {$apps}
    Fechar o app pode permitir excluí-los.
error-file-in-use = {$name} está em uso por: {$apps}
    Feche o app e tente novamente.
error-items-not-transferred = Estes itens não foram transferidos: {$names}
    Remover um ponto ou espaço no fim do nome, ou evitar nomes de dispositivo reservados (CON e similares), permite trabalhar com eles. Eles também podem já ter sumido.
error-attributes-not-changed = Os atributos destes itens não foram alterados: {$names}. Causa: {$cause}
error-attributes-not-changed-mixed = Os atributos destes itens não foram alterados: {$names}. Causa da primeira falha: {$cause}
error-timestamps-not-changed = A data e a hora destes itens não foram alteradas: {$names}. Causa: {$cause}
error-timestamps-not-changed-mixed = A data e a hora destes itens não foram alteradas: {$names}. Causa da primeira falha: {$cause}
error-items-not-synced = Estes itens não foram sincronizados: {$names}. Causa: {$cause}
error-items-not-synced-mixed = Estes itens não foram sincronizados: {$names}. Causa da primeira falha: {$cause}
error-text-undecodable = Contém bytes que não podem ser lidos como {$encoding}. Especifique novamente a codificação de origem
error-text-unmappable = Contém um caractere que não pode ser representado em {$target}: "{$ch}"
error-text-file-too-large = Arquivos maiores que {$limit_mib} MiB não podem ser convertidos
error-image-rotate-failed = Não foi possível girar {$name}. O arquivo pode estar danificado ou em uso por outro programa
error-image-rotate-link = {$name} é um link e não pode ser girado. O link foi deixado como está
error-text-not-converted = Estes arquivos não foram convertidos: {$names}. Causa: {$cause}
error-text-not-converted-mixed = Estes arquivos não foram convertidos: {$names}. Causa da primeira falha: {$cause}
error-image-not-rotated = Estas imagens não foram giradas: {$names}. Causa: {$cause}
error-image-not-rotated-mixed = Estas imagens não foram giradas: {$names}. Causa da primeira falha: {$cause}
error-decrypt-key-unavailable = Não é possível remover a criptografia (compactar um item criptografado também exige removê-la antes). Esta conta pode não ter o certificado (chave EFS) do usuário que criptografou o item, ou o acesso de gravação foi negado. Sem a chave, executar como administrador não ajuda.
error-acl-not-adjusted = Não foi possível ajustar o controle de acesso destes itens: {$names}
    Os itens em si foram transferidos. As permissões deles são as que o Windows teria dado, então verifique as propriedades no Explorador de Arquivos se isso importar aqui.
error-unaddressable-destination = Não é possível transferir para esta pasta: {$name}
    Remova o ponto ou espaço no fim do nome da pasta, ou evite nomes de dispositivo reservados (CON e similares).
error-title-default = Erro
error-unsupported = Operação não compatível.
error-search-unsupported = {$message}
search-unsupported-cloud-content = A pesquisa de conteúdo não está disponível aqui
search-unsupported-recycle-condition = Não é possível usar esta condição na Lixeira
search-everything-no-reply = O Everything não respondeu. A pesquisa não foi concluída; tente novamente ou desative o Everything em Configurações > Pesquisa > Índice.
search-unsupported-base = Não é possível pesquisar a partir deste local
search-unsupported-in-location = Pastas de pesquisa (in:) não podem ser especificadas para este local
search-unsupported-in-not-local = Somente pastas locais podem ser especificadas como pastas de pesquisa (in:): { $root }
search-unsupported-cloud-exclude-content = Padrões de exclusão (exclude:) não podem ser combinados com a pesquisa de conteúdo na nuvem
error-overwrite-unsupported = Não é possível substituir { $name } porque o destino não permite substituição. Copie ou mova o item com outro nome, ou exclua antes o item de destino.
error-file-too-large-for-fs = "{$name}" tem 4 GB ou mais e não pode ser colocado em um destino {$fs}
error-shell-enum-unsupported = Não é possível exibir o conteúdo de: {$name}
error-recycle-bin-item-not-openable = Itens da Lixeira não podem ser abertos. Restaure-o primeiro.
error-restore-failed = Não foi possível restaurar alguns itens da Lixeira ({$count}). Os locais originais podem não existir mais.
error-recycle-bin-delete-failed = Alguns itens não foram encontrados na Lixeira ({$count}). Outro aplicativo pode tê-los excluído antes.
error-external-open = Não foi possível abrir com um aplicativo externo ({$scheme}). Verifique se o aplicativo correspondente está instalado.
error-elevation-failed = Não foi possível iniciar como administrador ({$message}).
error-elevation-untrusted = Nenhum terminal pôde ser iniciado como administrador. Os executáveis encontrados estão em locais que não administradores podem substituir, por isso não são usados na elevação.
error-external-open-unavailable = Não foi possível determinar uma URL para abrir este arquivo.
error-edit-action-unavailable = Nenhum aplicativo está associado à edição deste arquivo.
error-shortcut-target-not-found = O destino do atalho não foi encontrado: {$path}
error-symlink-target-not-found = O destino do link simbólico "{$name}" não foi encontrado.
error-symlink-target-unreadable = Não foi possível verificar o destino do link simbólico "{$name}".
error-link-privilege-required = Criar um link simbólico exige o Modo de Desenvolvedor ou execução como administrador.
error-hardlink-across-volumes = Um link físico só pode ser criado no mesmo volume do original.
error-link-replaces-source = O link substituiria o próprio destino: {$name}
error-link-replace-kept-aside = Não foi possível devolver "{$name}" ao nome original depois que a substituição pelo link falhou. Ele foi mantido como "{$kept_as}". Causa: {$cause}
error-link-replace-kept-aside-link-left = Não foi possível devolver "{$name}" ao nome original depois que a substituição pelo link falhou. Ele foi mantido como "{$kept_as}". O link criado permanece com o nome original "{$name}" (não foi possível removê-lo: {$link_cause}). Desfazer remove este link. Causa da falha na substituição: {$cause}
error-link-replace-kept-aside-link-left-no-undo = Não foi possível devolver "{$name}" ao nome original depois que a substituição pelo link falhou. Ele foi mantido como "{$kept_as}". O link criado permanece com o nome original "{$name}" (não foi possível removê-lo: {$link_cause}). Causa da falha na substituição: {$cause}
error-link-replace-kept-aside-link-maybe-left = Não foi possível devolver "{$name}" ao nome original depois que a substituição pelo link falhou. Ele foi mantido como "{$kept_as}". O link criado pode permanecer com o nome original "{$name}" (não foi possível removê-lo: {$link_cause}; não foi possível verificar se ele ainda existe). Se ainda existir, Desfazer o remove. Causa da falha na substituição: {$cause}
error-link-replace-kept-aside-link-maybe-left-no-undo = Não foi possível devolver "{$name}" ao nome original depois que a substituição pelo link falhou. Ele foi mantido como "{$kept_as}". O link criado pode permanecer com o nome original "{$name}" (não foi possível removê-lo: {$link_cause}; não foi possível verificar se ele ainda existe). Causa da falha na substituição: {$cause}
error-link-undo-replaced = Desfazer não excluiu estes links porque foram substituídos por outro item: {$replaced}
error-link-undo-held = Desfazer deixou estes links no lugar porque não foi possível verificar se ainda existem. Execute Desfazer novamente depois que a conexão voltar para excluí-los: {$held}
error-link-undo-replaced-and-held = Desfazer não excluiu estes links porque foram substituídos por outro item: {$replaced}. Desfazer deixou estes links no lugar porque não foi possível verificar se ainda existem. Execute Desfazer novamente depois que a conexão voltar para excluí-los: {$held}
error-smb-connection = Erro de conexão SMB: {$message}
error-smb-connection-title = Erro de conexão SMB
error-smb-auth = Falha na autenticação: {$server}
error-smb-auth-title = Erro de autenticação SMB
error-smb-timeout = Tempo de conexão esgotado: {$server}
error-smb-timeout-title = Tempo esgotado do SMB
error-network-unreachable = Não foi possível alcançar o servidor { $server } (sem resposta). Verifique a conexão de rede e se o servidor está em execução.
error-detail-migemo-loader-start-failed = Não foi possível iniciar o carregamento do dicionário
error-detail-not-signed-in = Sem login
error-detail-token-refresh-failed = Falha ao renovar o token. Entre novamente.
error-detail-token-refresh-unavailable = Não foi possível acessar o serviço de entrada para renovar o token. Verifique a conexão de rede e tente novamente. ({$message})
error-detail-no-refresh-token = Nenhum token de renovação disponível
error-detail-background-refresh-failed = Falha na renovação do token em segundo plano: {$message}
error-detail-browser-launch-failed = Falha ao iniciar o navegador
error-detail-auth-timeout = Tempo esgotado
error-detail-nested-archive-name = Não foi possível determinar o nome do arquivo compactado aninhado: {$path}
error-detail-temp-dir-create-failed = Falha ao criar uma pasta temporária: {$message}
error-detail-temp-file-create-failed = Falha ao criar um arquivo temporário: {$message}
error-detail-nested-archive-extract-failed = Falha ao extrair o arquivo compactado aninhado: {$message}
error-detail-no-folder-name = O nome da pasta está ausente
error-detail-archive-write-encrypted = Gravar em um arquivo compactado que contém entradas criptografadas não é permitido
error-detail-archive-write-zip64 = Gravar em arquivos compactados maiores que 4 GiB ou com 65.535 entradas ou mais (ZIP64) não é permitido
error-detail-archive-write-layout = Este formato de arquivo compactado (autoextraível ou dividido) não pode ser gravado
error-detail-archive-write-replace-failed = Não foi possível substituir o arquivo compactado; outro programa pode estar usando-o
error-detail-archive-write-corrupt = O arquivo compactado parece estar danificado e não pode ser gravado: {$message}
error-detail-archive-write-batch-ended = A gravação no arquivo compactado não foi concluída porque a operação terminou antes
error-detail-archive-move-into-itself = Um arquivo compactado (ou uma pasta que o contém) não pode ser movido para dentro dele mesmo
error-detail-move-onto-itself = A origem e o destino da movimentação são os mesmos
error-detail-exe-path-unavailable = Não foi possível determinar o caminho do executável: {$message}
error-detail-jump-list-update-failed = Falha ao atualizar a lista de atalhos: {$message}
error-detail-job-panicked = A tarefa foi encerrada de forma anormal: {$message}
error-detail-git-status-failed = Não foi possível executar git status
error-detail-shortcut-create-failed = Falha ao criar o atalho: {$message}
error-detail-smb-access-denied = Acesso negado: {$path}
error-detail-smb-server-unreachable = Não foi possível conectar ao servidor: {$path}
error-detail-smb-session-disconnected = A sessão foi desconectada: {$path}
error-detail-smb-share-not-found = O nome do compartilhamento não foi encontrado: {$path}
error-detail-smb-network-unreachable = A rede está inacessível: {$path}
error-detail-smb-not-authenticated = O compartilhamento não foi encontrado ou a conexão não está autenticada: {$path}
error-detail-smb-gen-failure = Não foi possível conectar. Conexões com um servidor que acabou de falhar podem ser recusadas por um tempo (informe as credenciais ou aguarde cerca de um minuto e tente novamente): {$path}
error-detail-smb-other = Erro de SMB (Win32={$code}): {$path}
error-detail-unexpected-state = Ocorreu um estado interno inesperado ({$detail})
error-detail-location-mismatch = Este local não pode ser tratado aqui ({$detail})
error-detail-fs-no-write = Este local não permite gravação
error-detail-fs-no-read = Este local não permite leitura
error-detail-fs-no-compress = Este local não permite compactação
error-detail-fs-no-extract = Este local não permite extração
error-detail-fs-no-links = Este local não permite criar links
error-detail-fs-no-link-over-folder = Este local não permite substituir uma pasta por um link
error-detail-fs-no-permanent-delete = Este local não permite exclusão permanente
error-detail-fs-no-trash-restore = Este local não permite restaurar da lixeira
error-detail-tags-unavailable = As etiquetas não estão disponíveis: {$path}
error-detail-service-not-signed-in = {$service} não está configurado ou não está conectado
error-detail-archive-provider-missing = Nenhum provedor consegue abrir este arquivo compactado: {$path}
error-detail-archive-entry-not-found = Não encontrado no arquivo compactado: {$path}
error-detail-archive-invalid-cab = Não é um arquivo CAB válido
error-detail-archive-name-collision = Não foi possível ler {$name}: nomes no arquivo compactado colidem após a conversão
error-detail-archive-unsupported-extension = Extensão não compatível: {$ext}
error-detail-archive-unknown-extension = A extensão deste arquivo compactado não é reconhecida
error-detail-archive-damaged = O arquivo compactado está danificado ou não pode ser lido ({$detail})
error-detail-archive-source-changed = {$path} foi alterado durante a compactação
error-detail-source-replaced-during-retry = O arquivo foi substituído por outro durante a nova tentativa
error-detail-write-incomplete = Não foi possível gravar os dados por completo ({$detail})
error-detail-refuse-overwrite = O arquivo existente foi deixado como estava porque não pôde ser lido ou preservado: {$path}
error-detail-path-no-parent = O caminho não tem pasta pai
error-detail-path-no-name = O caminho não tem nome de arquivo
error-detail-reparse-not-removed = Este link não é removido aqui porque o destino pode não estar vazio
error-detail-junction-network = Uma junção não pode apontar para um caminho de rede
error-detail-compress-encrypt-exclusive = Compactação e criptografia não podem ser definidas ao mesmo tempo
error-detail-recycle-bin-failed = A operação da Lixeira falhou: {$message}
error-detail-shell-failed = A operação do shell do Windows falhou ({$detail})
error-detail-replace-failed = Não foi possível substituir o arquivo ({$detail})
error-detail-watch-failed = Não foi possível monitorar a pasta: {$path} ({$message})
error-detail-name-empty = O nome está vazio
error-detail-name-forbidden-chars = O nome contém caracteres que não podem ser usados: {$name}
error-detail-name-control-chars = O nome contém caracteres de controle: {$name}
error-detail-name-trailing = O nome não pode terminar com espaço ou ponto: {$name}
error-detail-name-reserved = Este nome é reservado pelo Windows: {$name}
error-detail-folder-path-empty = O caminho da pasta está vazio
error-detail-folder-path-control-chars = O caminho da pasta contém caracteres de controle: {$path}
error-detail-folder-path-slash = O caminho da pasta não pode conter barra (/): {$path}
error-detail-folder-path-component = Parte {$part} inválida no caminho: {$reason}
error-detail-migemo-no-entries = O dicionário do Migemo não tem entradas: {$path}
error-detail-migemo-too-large = O dicionário do Migemo é grande demais para ser carregado (mais de {$limit} MB): {$path}
error-detail-remote-edit-snapshot-unreadable = Não foi possível ler novamente a cópia a ser gravada de volta
error-detail-upload-cancelled = O carregamento foi cancelado
error-detail-upload-interrupted = O carregamento terminou inesperadamente ({$detail})
error-detail-client-start-failed = Não foi possível preparar a conexão ({$detail})
error-detail-server-response-invalid = O servidor retornou uma resposta que não pôde ser compreendida ({$detail})
error-detail-server-operation-failed = O servidor informou uma falha ({$detail})
error-detail-connection-failed = A conexão falhou ({$detail})
error-detail-credentials-rejected = O servidor rejeitou as informações de login. Verifique o que foi informado para esta conexão ({$detail})
error-detail-proxy-auth-required = O proxy entre este computador e o servidor exige autenticação ({$detail})
error-detail-credentials-unusable = Esta conexão não tem informações de login utilizáveis. Edite a conexão e informe-as
error-detail-username-required = O nome de usuário é obrigatório. Informe-o nas configurações desta conexão
error-detail-connect-timeout = A conexão com {$host} esgotou o tempo. Verifique o nome do host, a porta e a rede
error-detail-server-timeout = O servidor não respondeu a tempo
error-detail-host-not-resolved = Não foi possível resolver o nome do host: {$host}. Verifique as configurações desta conexão
error-detail-tls-failed = A conexão segura falhou. O certificado do servidor pode não ser confiável ({$detail})
error-detail-private-key-load-failed = Não foi possível carregar a chave privada. Verifique o arquivo e sua frase secreta: {$message}
error-detail-ssh-agent-unavailable = Nenhum agente SSH disponível. Inicie o Pageant ou outro agente SSH ({$detail})
error-detail-ssh-agent-list-failed = Não foi possível ler as chaves do agente SSH: {$message}
error-detail-ssh-agent-empty = O agente SSH não contém chaves. Adicione uma com ssh-add
error-detail-ssh-agent-sign-failed = O agente SSH não conseguiu assinar com a chave {$name}: {$message}
error-detail-ssh-agent-keys-rejected = O servidor rejeitou todas as chaves do agente SSH (tentadas: {$count})
error-detail-ssh-agent-timeout = O agente SSH não respondeu. Verifique se está em execução e desbloqueado
error-detail-host-key-unknown = A chave do host deste servidor ainda não é confiável: {$fingerprint}
error-detail-host-key-mismatch = A chave do host deste servidor mudou, portanto alguém pode estar interceptando a conexão. Armazenada: {$stored}. Apresentada: {$presented}
error-detail-timestamp-out-of-range = O servidor não consegue armazenar esta data e hora
error-detail-fs-no-set-time = Este local não permite alterar a data de modificação
error-detail-existence-unconfirmed = Não foi possível confirmar se {$path} existe porque parte de {$parent} não pôde ser lida
error-detail-copy-onto-itself = {$path} não pode ser copiado ou movido sobre si mesmo
error-detail-copy-into-itself = {$path} não pode ser copiado ou movido para dentro de si mesmo
error-detail-not-a-file = Este local não é um arquivo, portanto não pode ser lido
error-detail-folder-not-empty = A pasta não está vazia: {$path}
error-detail-s3-clock-skew = O servidor rejeitou a solicitação porque o relógio deste computador está incorreto. Corrija o relógio ({$detail})
error-detail-s3-wrong-region = O servidor rejeitou a região desta conexão. Verifique a região ({$detail})
error-detail-s3-bucket-elsewhere = O bucket está em outra região. Verifique o ponto de extremidade e a região desta conexão ({$detail})
error-detail-s3-object-and-prefix = {$path} é ao mesmo tempo um objeto e uma pasta no S3. Renomeie um deles antes de copiar, mover ou excluir
error-detail-s3-no-bucket-ops = Buckets não podem ser criados, excluídos, renomeados, movidos nem gravados como itens aqui. Use o console ou a CLI da AWS para gerenciá-los
error-detail-seafile-no-library-ops = Bibliotecas não podem ser criadas, excluídas, renomeadas nem movidas aqui. Gerencie-as na interface web do Seafile
error-detail-seafile-colon-name = Nomes com dois-pontos (:) não podem ser copiados nem movidos no Seafile
error-detail-seafile-quota = A cota de armazenamento do Seafile foi excedida ({$detail})
error-detail-landed-remains-delete = Não foi possível excluir o item existente, então o item transferido permanece no servidor como {$name}: {$cause}
error-detail-landed-remains-rename = Não foi possível dar ao item o nome solicitado, então ele permanece no servidor como {$name}: {$cause}
error-detail-webdav-redirected = O servidor redirecionou a solicitação. Verifique a barra final das pastas, ou a URL base e o esquema desta conexão ({$detail})
error-detail-device-failed = O dispositivo não concluiu a operação ({$detail})
error-detail-device-item-unreadable = Não foi possível ler um item do dispositivo. Verifique se o dispositivo está desbloqueado ({$detail})
error-detail-running-instance-unreachable = Não foi possível contatar a janela do NextFiler que já está em execução
error-detail-update-check-failed = A verificação de atualização falhou ({$detail})
error-detail-upload-failed = O carregamento falhou ({$detail})
error-detail-download-failed = O download falhou ({$detail})
error-detail-invalid-timestamp = Esta data e hora não podem ser definidas neste local
error-detail-cloud-no-web-url = Este item não tem endereço web
error-detail-cloud-not-web-url = Este não é um endereço web: {$url}
error-detail-restore-parent-not-restored = Não foi possível restaurar {$name}: restaure primeiro a pasta pai
error-detail-restore-parent-moved = Não foi possível restaurar {$name}: a pasta original foi movida
error-detail-restore-failed = Não foi possível restaurar {$name} ({$detail})
error-detail-restore-in-progress = A restauração ainda está em andamento; verifique novamente mais tarde: {$path}
error-detail-graph-name-has-slash = {$service} não consegue tratar um item cujo nome contém barra (/): {$name}
error-detail-graph-cross-drive = Copiar ou mover entre unidades não é permitido
error-detail-graph-no-write-at-root = Não é possível gravar um arquivo na raiz da unidade
error-detail-graph-search-needs-term = Informe um termo ou conteúdo a pesquisar
error-detail-graph-drive-not-found = A unidade não foi encontrada: {$name}
error-detail-token-file-unreadable = Não foi possível ler as informações de login salvas. Entre novamente. ({$message})
error-detail-credential-encrypt-failed = Não foi possível criptografar as credenciais: {$message}
error-detail-credential-decrypt-failed = Não foi possível descriptografar as credenciais salvas: {$message}
error-detail-mega-credentials-rejected = O MEGA rejeitou o e-mail, a senha ou o código de dois fatores
error-detail-mega-storage-quota = A cota de armazenamento do MEGA foi excedida. Libere espaço ou altere seu plano. ({$detail})
error-detail-mega-transfer-quota = A cota de transferência do MEGA foi excedida ({$detail})
error-detail-mega-transfer-quota-wait = A cota de transferência do MEGA foi excedida. Tente novamente em {$seconds} s. ({$detail})
error-detail-mega-blocked = O recurso ou a conta está bloqueado pelo MEGA ({$detail})
error-detail-mega-integrity = Os dados falharam na verificação de integridade ({$detail})
error-detail-mega-proof-of-work = Não foi possível concluir a prova de trabalho exigida pelo MEGA. Tente novamente mais tarde.
error-detail-mega-node-undecryptable = Não foi possível descriptografar este item (nó {$node})
error-detail-mega-no-rubbish-bin = Esta conta não tem lixeira
error-detail-mega-landed-rename-failed = O item transferido permanece no servidor (nó {$node}), mas falhou ao renomeá-lo: {$cause}
error-detail-mega-landed-trash-failed = O item transferido está no servidor, mas não foi possível mover o arquivo existente (nó {$node}) para a lixeira: {$cause}
error-detail-path-not-folder = Isto não é uma pasta: {$path}
error-detail-fs-no-set-attributes = Este local não permite alterar os atributos do arquivo
error-detail-name-dots = {$name} não pode ser usado como nome
error-detail-sign-in-failed = Falha ao entrar ({$detail})
error-detail-tenant-id-invalid = O ID de locatário da Microsoft em {$key} não é válido. Defina o ID de locatário (um GUID), um nome de domínio ou common / organizations / consumers.
error-detail-not-a-file-write = Este local não é um arquivo, portanto não pode ser gravado
error-detail-mega-session-invalid = A sessão salva do MEGA não pode ser usada. Entre novamente. ({$detail})
confirmation-title = Confirmação
exit-confirmation-message = Tem certeza de que deseja sair?
confirmation-delete-single = Tem certeza de que deseja excluir "{$name}"?
confirmation-delete-multiple = Tem certeza de que deseja excluir { $count ->
    [one] { $count } item a seguir
   *[other] os { $count } itens a seguir
}?
confirmation-title-delete-permanent = Excluir permanentemente
confirmation-delete-permanent-single = "{$name}" será excluído permanentemente sem passar pela Lixeira. Isso não pode ser desfeito.
confirmation-delete-permanent-multiple = { $count ->
    [one] { $count } item a seguir será excluído
   *[other] { $count } itens a seguir serão excluídos
} permanentemente sem passar pela Lixeira. Isso não pode ser desfeito.
confirmation-delete-filtered = { $count ->
    [one] { $count } arquivo correspondente ao filtro salvo "{ $name }" ({ $query }) será movido
   *[other] { $count } arquivos correspondentes ao filtro salvo "{ $name }" ({ $query }) serão movidos
} para a Lixeira. As pastas em si não são excluídas.{ $skipped ->
    [0] {""}
   *[other] { " " }Pastas ou links ilegíveis não incluídos: { $skipped }.
}
confirmation-delete-more = …e mais {$count}
confirmation-overwrite-title = Confirmar substituição
confirmation-overwrite-message =
    "{$name}" já existe no destino.
    Escolha qual manter.
confirmation-overwrite-source = Origem
confirmation-overwrite-dest = Destino (existente)
confirmation-overwrite-section-named = {$label}: {$name}
confirmation-overwrite-size = Tamanho: {$value}
confirmation-overwrite-modified = Modificado: {$value}
confirmation-overwrite-marker-newer = mais recente
confirmation-overwrite-marker-larger = maior
confirmation-overwrite-marked = {$text} ({$marker})
confirmation-overwrite-apply-to-all = Aplicar a todos os arquivos restantes
confirmation-overwrite-overwrite = Substituir(&O)
confirmation-overwrite-skip = Ignorar(&S)
confirmation-overwrite-keep-both = Manter ambos(&B)
label-overwrite-button = Botão Substituir
label-skip-button = Botão Ignorar
progress-dialog-title-default = Operação de arquivo
progress-dialog-cancelling = Cancelando...
progress-speed = {$size}/s
progress-eta = {$time} restantes
progress-rate-line = {$speed}  {$eta}
duration-hours-minutes = aprox. {$hours} h {$minutes} min
duration-minutes = aprox. {$minutes} min
duration-minutes-seconds = aprox. {$minutes} min {$seconds} s
duration-seconds = aprox. {$seconds} s
progress-calculating-size = Calculando tamanho...
progress-collecting-items = Coletando itens... (encontrados: { $found })
progress-checking-tags = Verificando arquivos etiquetados... ({ $done } de { $total })
progress-operation-copy = Copiando...
progress-operation-move = Movendo...
progress-operation-masked = {$operation} (máscara {$mask})
progress-operation-lift = Elevando...
progress-operation-delete = Excluindo...
progress-operation-delete-permanent = Excluindo permanentemente...
progress-operation-filtered-delete-scan = Verificando arquivos a excluir...
progress-operation-shortcut = Criando atalho...
progress-operation-link = Criando link...
progress-operation-unblock = Desbloqueando...
shortcut-name-suffix = {" "}- Atalho
drag-menu-copy = Copiar aqui
drag-menu-move = Mover aqui
drag-menu-shortcut = Criar atalhos aqui
drag-menu-cancel = Cancelar
progress-operation-undo = Desfazendo...
progress-operation-redo = Refazendo...
progress-operation-batch-rename = Renomeando arquivos...
progress-operation-create-dir = Criando pasta...
progress-operation-bulk-create = Criando arquivos...
progress-operation-create-file = Criando arquivo...
progress-operation-create-from-template = Criando a partir de modelo...
progress-operation-paste-as-file = Criando um arquivo a partir da área de transferência...
progress-operation-rename = Renomeando...
progress-operation-compress = Compactando...
progress-operation-extract = Extraindo...
progress-operation-split = Dividindo...
progress-operation-join = Unindo...
progress-operation-restore-all = Restaurando tudo...
op-target-many = { $name } e mais { $count }
op-target-to-dest = { $target } → { $dest }
batch-rename-title = Renomeação em lote
batch-rename-preset-label = Predefinição:
batch-rename-preset-save = Salvar
batch-rename-preset-delete = Excluir
batch-rename-preset-overwrite-confirm = Já existe uma predefinição chamada "{ $name }". Substituí-la?
batch-rename-preset-delete-confirm = Excluir a predefinição "{ $name }"?
batch-rename-name-label = Nome:
batch-rename-search-label = Localizar:
batch-rename-replace-label = Substituir por:
batch-rename-counter-label = Contador:
batch-rename-seq-start = Início:
batch-rename-seq-step = Incremento:
batch-rename-seq-width = Dígitos:
batch-rename-pad-label = Preencher:
batch-rename-pad-enable = Preencher números
batch-rename-pad-auto = Automático (igualar ao mais longo)
batch-rename-pad-target = Alvo:
batch-rename-pad-target-all = Todos
batch-rename-pad-target-first = Primeiro
batch-rename-pad-target-last = Último
batch-rename-pad-target-nth = N-ésimo
batch-rename-case-label = Converter:
batch-rename-case-none = Inalterado
batch-rename-case-upper = MAIÚSCULAS
batch-rename-case-lower = minúsculas
batch-rename-case-title = Iniciais Maiúsculas
batch-rename-include-extension = Incluir extensão do arquivo
batch-rename-replace-extension = Substituir também a extensão
batch-rename-mode-label = Modo:
batch-rename-mode-fixed = Texto simples(&P)
batch-rename-mode-wildcard = Curinga(&W)
batch-rename-mode-regex = Regex(&X)
batch-rename-ignore-case = Ignorar maiúsculas
batch-rename-invalid-pattern = Padrão de pesquisa inválido: {$detail}
batch-rename-col-old = Nome atual
batch-rename-col-new = Novo nome
batch-rename-col-status = Status
batch-rename-status-ok = Renomear
batch-rename-status-unchanged = Sem alteração
batch-rename-status-duplicate = Nome duplicado
batch-rename-status-exists = Já existe
batch-rename-status-invalid = Nome inválido
batch-rename-status-pending = Carregando...
batch-rename-status-missing = Sem valor (ignorado)
batch-rename-summary = A renomear: {$changed}, conflitos: {$conflicts}
batch-rename-summary-with-skipped = A renomear: {$changed}, ignorados: {$skipped}, conflitos: {$conflicts}
batch-rename-summary-loading = Carregando...
batch-rename-invalid-date-format = Formato de data inválido: {$format}
batch-rename-invalid-token = Código inválido: {$token}
batch-rename-insert-metadata = Macros(&M)...
batch-rename-insert-metadata-name = Macros(&N)...
batch-rename-token-name = Nome original
batch-rename-token-name-part = Parte do nome original (caracteres 1-8)
batch-rename-token-ext = Extensão
batch-rename-token-counter = Contador
batch-rename-token-counter-hex = Contador (hex)
batch-rename-token-taken = Data da foto
batch-rename-token-taken-ymdhm = Data da foto (A-M-D_HHMM)
batch-rename-token-width = Largura
batch-rename-token-height = Altura
batch-rename-token-title = Título
batch-rename-token-artist = Artista
batch-rename-token-album = Álbum
batch-rename-token-pages = Páginas
batch-rename-token-created = Data de criação
batch-rename-token-created-ymd = Data de criação (A-M-D)
batch-rename-token-modified = Data de modificação
batch-rename-token-modified-ymd = Data de modificação (A-M-D)
batch-rename-token-parent = Nome da pasta pai
batch-rename-token-grandparent = Nome da pasta avó
batch-rename-execute = Renomear(&R)
batch-rename-cancel = Cancelar
progress-remaining-jobs = {" "}({$count} na fila)
progress-operation-verifying = { $operation } (verificando)
progress-operation-apply-viewprops = Aplicando configurações de exibição...
apply-viewprops-progress = { $count ->
    [one] Processando {$count} pasta...
   *[other] Processando {$count} pastas...
}
unblock-progress-collecting = Coletando destinos... ({$count})
menu-view-apply-viewprops = Aplicar configurações de exibição a todas as subpastas(&S)
confirm-apply-viewprops-title = Aplicar configurações de exibição a todas as subpastas
confirm-apply-viewprops-message = Aplicar as configurações de exibição atuais (modo de exibição, classificação, colunas, arquivos ocultos) a todas as subpastas desta pasta? As configurações individuais de cada subpasta serão substituídas.
confirm-unblock-title = Desbloquear
confirm-unblock-message = { $count ->
    [one] Remover a Marca da Web (Zone.Identifier) de {$count} item selecionado?
   *[other] Remover a Marca da Web (Zone.Identifier) de {$count} itens selecionados?
 } Pastas são processadas recursivamente: todos os arquivos e subpastas dentro delas também serão desbloqueados (junções e links simbólicos não são seguidos).
confirm-edit-many-title = Editar vários arquivos
confirm-edit-many-message = { $count ->
    [one] Abrir { $count } arquivo no editor?
   *[other] Abrir { $count } arquivos no editor?
}
confirm-remote-edit-upload-title = Carregar alterações
confirm-remote-edit-upload-message = Carregar as alterações de "{ $name }" para { $location }, substituindo o original?
confirm-remote-edit-upload-message-here = Carregar as alterações de "{ $name }" para o local original, substituindo o original?
confirm-user-command-many-title = Executar o comando repetidamente
confirm-user-command-many-message = { $count ->
    [one] Iniciar { $count } processo?
   *[other] Iniciar { $count } processos?
}
menu-view-reset-props = Redefinir configurações de exibição desta pasta(&D)
toast-view-props-reset = As configurações de exibição desta pasta foram redefinidas para o padrão
toast-view-props-none = Esta pasta não tem configurações de exibição próprias
toast-view-props-reset-failed = Não foi possível redefinir as configurações de exibição (a configuração não pôde ser salva)
error-title-with-op = {$opname} - Erro
op-unknown = Operação({$op_type})
error-dialog-show-failed = Falha ao exibir a caixa de diálogo: {$message}
error-property-change-title = Erro ao alterar propriedades
error-failed-to-create = Não foi possível criar {$name}: {$message}
error-get-module-handle-failed = Falha em GetModuleHandleW: {$message}
error-load-cursor-failed = Falha em LoadCursorW: {$message}
error-load-icon-failed = Falha em LoadIconW: {$message}
error-create-window-failed = Falha em CreateWindowExW: {$message}
label-ok-button = Botão OK
label-cancel-button = Botão Cancelar
label-edit-control = Controle de edição
label-datetime-picker = DateTimePicker
label-checkbox = Caixa de seleção
status-search = Pesquisa: {$query}
status-search-tagged = Pesquisa [{$tags}]: {$query}
status-search-tag-substring = trecho
status-search-tag-marked = somente marcados
status-search-tag-separator = {", "}
file-size-dir = <DIR>
label-col-name = Nome
label-col-size = Tamanho
label-col-type = Tipo
label-col-modified = Data de modificação
label-col-created = Data de criação
label-col-status = Status
label-col-zone = Zona
label-col-tags = Etiquetas
label-col-date-taken = Data da foto
label-col-dimensions = Dimensões
label-col-title = Título
label-col-artist = Artista
label-col-album = Álbum
label-col-pages = Páginas
label-col-location = Local
sync-status-online-only = Disponível quando online
sync-status-available = Disponível neste dispositivo
sync-status-always-available = Sempre disponível neste dispositivo
sync-status-pending = Sincronização pendente
sync-status-excluded = Deixado de fora (sem sincronizar)
zone-local-machine = Computador local
zone-intranet = Intranet local
zone-trusted = Sites confiáveis
zone-internet = Internet
zone-restricted = Sites restritos
zone-unknown = Zona desconhecida
gesture-tip-command = Comando
gesture-tip-unassigned = (Não atribuído)
overlay-tip-label = Estado
overlay-state-modified = Modificado
overlay-state-added = Adicionado
overlay-state-removed = Removido
overlay-state-conflict = Conflito
overlay-state-untracked = Não rastreado
error-serialize-failed = Falha ao serializar os dados.
error-mutex-poison-history = Os dados compartilhados do histórico (Mutex) estão em estado inválido (poisoned).
error-mutex-poison-registered = Os dados compartilhados dos favoritos (Mutex) estão em estado inválido (poisoned).
ipc-forward-failed-title = NextFiler
ipc-forward-failed-message = Não foi possível enviar a solicitação à instância do NextFiler em execução.

# #3418: window title when the user data folder is overridden (shows the folder).
window-title-separate-user-data = { $app } — dados do usuário: { $path }
# #3418: a second launch of the same executable folder on another user data folder stops.
exe-folder-in-use-message = Um NextFiler desta pasta já está em execução com outra pasta de dados do usuário. Feche-o primeiro ou inicie este a partir de uma cópia do NextFiler em outra pasta.
error-sp-login-title = Erro ao entrar no SharePoint
error-odp-login-title = Erro ao entrar no OneDrive Pessoal
status-odp-connected = OneDrive (Pessoal): {$user}
status-odp-connected-anonymous = OneDrive (Pessoal): conectado
error-gd-login-title = Erro ao entrar no Google Drive
status-gd-connected = Google Drive: {$user}
status-gd-connected-anonymous = Google Drive: conectado
error-dropbox-login-title = Erro ao entrar no Dropbox
status-dropbox-connected = Dropbox: {$user}
status-dropbox-connected-anonymous = Dropbox: conectado
error-box-login-title = Erro ao entrar no Box
error-pcloud-login-title = Erro ao entrar no pCloud
status-box-connected = Box: {$user}
status-box-connected-anonymous = Box: conectado
status-pcloud-connected = pCloud: {$user}
status-pcloud-connected-anonymous = pCloud: conectado
menu-smb-connect = Conectar a compartilhamento SMB(&S)...
smb-connect-dialog-title = Conectar a compartilhamento SMB
smb-connect-dialog-server = Servidor:
smb-connect-dialog-share = Recurso:
smb-connect-dialog-use-credentials = Especificar credenciais
smb-connect-dialog-username = Usuário:
smb-connect-dialog-password = Senha:
smb-connect-dialog-domain = Domínio:
smb-connect-dialog-save-credentials = Salvar credenciais
smb-connect-dialog-connect = Conectar
smb-connect-dialog-error-empty-server = Informe o nome de um servidor
smb-connect-dialog-error-empty-share = Informe o nome de um compartilhamento
smb-connect-dialog-error-empty-username = Informe um nome de usuário
smb-connect-dialog-error-empty-password = Informe uma senha
smb-connect-dialog-error-connect-failed = Não foi possível conectar: { $message }
sftp-connect-dialog-title = Conectar a servidor SFTP
sftp-connect-dialog-host = Host:
sftp-connect-dialog-port = Porta:
sftp-connect-dialog-user = Usuário:
sftp-connect-dialog-auth-method = Autenticação:
sftp-connect-dialog-auth-password = Senha
sftp-connect-dialog-auth-key = Arquivo de chave privada
sftp-connect-dialog-auth-agent = Agente SSH
sftp-connect-dialog-password = Senha:
sftp-connect-dialog-key-file = Chave privada:
sftp-connect-dialog-passphrase = Frase secreta:
sftp-connect-dialog-save-credentials = Salvar credenciais
sftp-connect-dialog-connect = Conectar
sftp-connect-dialog-error-empty-host = Informe o nome de um host
sftp-connect-dialog-error-invalid-port = Informe um número de porta válido (1-65535)
sftp-connect-dialog-error-empty-user = Informe um nome de usuário
sftp-connect-dialog-error-empty-password = Informe uma senha
sftp-connect-dialog-error-empty-key = Selecione um arquivo de chave privada
menu-sftp-connect = Conectar a servidor SFTP(&F)...
sftp-tofu-title = Verificar chave do host SFTP
sftp-tofu-unknown-host = Não é possível estabelecer a autenticidade do host '{ $host }'.
    Impressão digital da chave: { $fingerprint }
    Tem certeza de que deseja continuar conectando?
sftp-tofu-mismatch = AVISO: A chave do host '{ $host }' foi alterada!
    Isso pode indicar um ataque man-in-the-middle.
    Armazenada: { $stored }
    Apresentada: { $fingerprint }
    Deseja confiar na nova chave e continuar?
tofu-trust-store-preserved = Observação: não foi possível ler os registros de confiança salvos, e eles foram postos de lado. Um servidor registrado apenas neles é tratado como novo; se você já confiou neste servidor, uma alteração de chave não poderá ser detectada.
    Arquivo posto de lado: { $path }
    Esta observação permanece até que esse arquivo seja excluído.
tofu-trust-store-not-writable = Observação: não foi possível ler os registros de confiança salvos, então todo servidor é tratado como novo nesta sessão. Se você já confiou neste servidor, uma alteração de chave não poderá ser detectada.
    O arquivo foi deixado intacto, e a confiança neste servidor não será salva nesta sessão.
tofu-host-key-not-saved = Não foi possível salvar a chave do host: { $message }

    Ela é confiável somente nesta sessão. Depois que o NextFiler for reiniciado, você precisará verificá-la novamente.
tofu-cert-not-saved = Não foi possível salvar o certificado: { $message }

    Ele é confiável somente nesta sessão. Depois que o NextFiler for reiniciado, você precisará verificá-lo novamente.
tofu-cert-accepted-by-windows-not-saved = Não foi possível registrar o certificado: { $message }

    O Windows verifica este certificado, portanto você ainda pode se conectar sem um registro. Esta impressão digital é mantida apenas nesta sessão e não é usada para comparação após reiniciar o NextFiler.
tofu-cert-self-signed = autoassinado
tofu-cert-name-unknown = (desconhecido)
sftp-connect-error-title = Erro de conexão SFTP
sftp-connect-error-failed = Não foi possível conectar: { $message }
webdav-connect-dialog-title = Conectar a servidor WebDAV
webdav-connect-dialog-host = Host:
webdav-connect-dialog-port = Porta:
webdav-connect-dialog-path = Caminho base:
webdav-connect-dialog-user = Usuário:
webdav-connect-dialog-password = Senha:
webdav-connect-dialog-anonymous = Conectar sem credenciais
webdav-connect-dialog-use-tls = Usar HTTPS (recomendado)
webdav-connect-dialog-plain-warning = ⚠ HTTP simples não é criptografado
webdav-connect-dialog-save-credentials = Salvar credenciais
webdav-connect-dialog-connect = Conectar
webdav-connect-dialog-error-empty-host = Informe o nome de um host
webdav-connect-dialog-error-invalid-port = Informe um número de porta válido (1-65535)
webdav-connect-dialog-error-empty-user = Informe um nome de usuário (ou conecte sem credenciais)
webdav-connect-dialog-error-empty-password = Informe uma senha
menu-webdav-connect = Conectar a servidor WebDAV(&W)...
webdav-tofu-title = Verificar certificado do servidor WebDAV
webdav-tofu-unknown-cert = O Windows não consegue verificar o certificado do servidor '{ $host }' para este nome de host e ainda não é confiável.
    Assunto: { $subject }
    Emissor: { $issuer }
    Impressão digital do certificado: { $fingerprint }
    Deseja confiar neste certificado e continuar conectando?
webdav-tofu-mismatch = AVISO: O certificado do servidor '{ $host }' foi alterado!
    Isso pode indicar um ataque man-in-the-middle. O Windows não consegue verificar o novo certificado para este nome de host.
    Assunto: { $subject }
    Emissor: { $issuer }
    Armazenado: { $stored }
    Apresentado: { $fingerprint }
    Deseja confiar no novo certificado e continuar?
webdav-connect-error-title = Erro de conexão WebDAV
webdav-connect-error-failed = Não foi possível conectar: { $message }
ftp-connect-dialog-title = Conectar a servidor FTP
ftp-connect-dialog-host = Host:
ftp-connect-dialog-port = Porta:
ftp-connect-dialog-user = Usuário:
ftp-connect-dialog-password = Senha:
ftp-connect-dialog-anonymous = Conexão anônima
ftp-connect-dialog-use-tls = Usar FTPS (TLS) (recomendado)
ftp-connect-dialog-plain-warning = ⚠ FTP simples não é criptografado
ftp-connect-dialog-save-credentials = Salvar credenciais
ftp-connect-dialog-connect = Conectar
ftp-connect-dialog-error-empty-host = Informe o nome de um host
ftp-connect-dialog-error-invalid-port = Informe um número de porta válido (1-65535)
ftp-connect-dialog-error-empty-user = Informe um nome de usuário (ou selecione conexão anônima)
ftp-connect-dialog-error-empty-password = Informe uma senha
menu-ftp-connect = Conectar a servidor FTP(&T)...
ftp-tofu-title = Verificar certificado do servidor FTPS
ftp-tofu-unknown-cert = O Windows não consegue verificar o certificado do servidor '{ $host }' para este nome de host e ainda não é confiável.
    Assunto: { $subject }
    Emissor: { $issuer }
    Impressão digital do certificado: { $fingerprint }
    Deseja confiar neste certificado e continuar conectando?
ftp-tofu-mismatch = AVISO: O certificado do servidor '{ $host }' foi alterado!
    Isso pode indicar um ataque man-in-the-middle. O Windows não consegue verificar o novo certificado para este nome de host.
    Assunto: { $subject }
    Emissor: { $issuer }
    Armazenado: { $stored }
    Apresentado: { $fingerprint }
    Deseja confiar no novo certificado e continuar?
ftp-connect-error-title = Erro de conexão FTP
ftp-connect-error-failed = Não foi possível conectar: { $message }
menu-smb-connections = Gerenciar conexões SMB(&A)...
smb-connections-dialog-title = Gerenciar compartilhamentos SMB
smb-connections-dialog-col-server = Servidor
smb-connections-dialog-col-share = Compartilhamento
smb-connections-dialog-col-status = Status
smb-connections-dialog-status-connected = Conectado
smb-connections-dialog-status-disconnected = Desconectado
smb-connections-dialog-btn-new = Nova conexão...
smb-connections-dialog-btn-reconnect = Reconectar
smb-connections-dialog-btn-remove = Desconectar && remover
smb-connections-dialog-error-reconnect-failed = Não foi possível reconectar: { $message }
smb-connections-dialog-error-remove-failed = Não foi possível remover: { $message }
unc-path-missing-share-title = Caminho inválido
unc-path-missing-share = Inclua o nome de um compartilhamento (por exemplo, \\servidor\compartilhamento)
unc-connect-failed = Falha na conexão SMB: { $message }
dialog-settings-title = Configurações
settings-apply = Aplicar
settings-apply-failed = Não foi possível salvar as configurações: {$message}
dialog-settings-category-general = Geral
dialog-settings-category-language = Idioma
dialog-settings-category-view = Exibir
dialog-settings-category-filter = Filtro
dialog-settings-category-find = Pesquisa
dialog-settings-category-movement = Navegação
dialog-settings-category-mark = Marcas
dialog-settings-category-jobs = Tarefas
dialog-settings-category-external-apps = Aplicativos externos
dialog-settings-category-customize = Personalizar
dialog-settings-category-layout = Layout
dialog-settings-category-list = Lista de arquivos
dialog-settings-category-appearance = Aparência
dialog-settings-category-theme = Tema
dialog-settings-category-font = Fonte
dialog-settings-category-bookmarks = Favoritos
dialog-settings-category-google-drive = Google Drive
settings-google-drive-description = Registre o client_id / client_secret de um cliente OAuth de aplicativo para computador emitido no seu próprio projeto do Google Cloud.
settings-google-drive-client-id-label = client_id
settings-google-drive-client-secret-label = client_secret
settings-google-drive-export-description = O Google Docs e similares existem só no Drive, então copiá-los para outro lugar os converte para o formato escolhido aqui. CSV / TSV exportam apenas a primeira planilha.
settings-google-drive-export-document-label = Documentos
settings-google-drive-export-spreadsheet-label = Planilhas
settings-google-drive-export-presentation-label = Apresentações
settings-google-drive-export-drawing-label = Desenhos
dialog-settings-category-box = Box
settings-box-description = Registre o client_id / client_secret de um aplicativo OAuth 2.0 criado no seu próprio Box Developer Console. Adicione http://localhost:48485 como URI de redirecionamento (a porta deve ser exatamente a mesma).
settings-box-client-id-label = client_id
settings-box-client-secret-label = client_secret
dialog-settings-category-cloud = Rede
dialog-settings-category-cloud-general = Serviços
settings-cloud-description = Ative ou desative cada serviço de nuvem. Os serviços desativados ficam ocultos na árvore do painel esquerdo.
settings-language-label = Idioma
language-self-name = Português (Brasil)
settings-display-dual-pane = Painel duplo
settings-display-tree-view = Árvore de pastas
settings-display-tree-sections = Seções exibidas na árvore de pastas
settings-display-toolbar = Mostrar a barra de ferramentas
settings-display-status-bar = Mostrar a barra de status
settings-display-dim-inactive-pane = Esmaecer o painel inativo
settings-display-alternating-rows = Sombrear linhas alternadas na exibição de detalhes
settings-display-natural-sort = Comparar números nos nomes de arquivo numericamente (ordem natural)
settings-display-filter-clear-on-go-up = Subir um nível limpa antes o filtro rápido
settings-display-auto-fit-columns = Sempre ajustar todas as colunas da exibição de detalhes ao conteúdo
settings-display-auto-hide-columns = Ocultar automaticamente as colunas de menor prioridade quando o painel for estreito demais
settings-display-preview-advance-across-folders = Continuar a visualização na pasta seguinte
settings-display-preview-slideshow-interval = Intervalo da apresentação de slides em segundos (padrão { $default }; vazio usa o padrão)
dialog-settings-category-preview = Visualização
settings-preview-excludes-desc = Padrões de arquivos que não são carregados automaticamente ao serem selecionados (um por linha). "\\*" é tudo na rede, "L:\*" uma unidade inteira, "*.pdf" todo arquivo com essa extensão. Um padrão com separador ou ":" corresponde a um local; caso contrário, corresponde a um nome.
dialog-settings-category-editor = Editor
settings-editor-description = Escolha o editor com o qual a tecla E abre os arquivos. Deixe vazio para seguir a associação de arquivos do Windows (o verbo edit). Você pode adicionar argumentos depois do caminho do executável (o caminho do arquivo a abrir é acrescentado automaticamente).
settings-editor-command-label = Editor
settings-editor-browse = Procurar...
settings-editor-browse-title = Selecionar um editor
settings-editor-multiple-label = O que fazer quando vários itens estão marcados (passá-los juntos exige um editor explícito)
settings-editor-multiple-focused = Abrir só o item sob o cursor
settings-editor-multiple-together = Abrir tudo que está marcado em uma só execução
settings-editor-multiple-separate = Abrir tudo que está marcado, uma execução para cada
settings-editor-threshold-label = Pedir confirmação a partir deste número de arquivos (padrão { $default }; 0 nunca pergunta)
dialog-settings-category-open = Abrir com
settings-open-description = Escolha o aplicativo usado ao abrir um arquivo com Enter, com um clique duplo ou com a tecla X, por padrão de nome de arquivo. As associações de arquivos do Windows não são alteradas: uma regra daqui só vale quando corresponde. Argumentos podem vir depois do caminho do executável (o caminho do arquivo a abrir é acrescentado automaticamente).
settings-open-rules-label = Regras por nome (verificadas de cima para baixo; vale a primeira linha correspondente, uma linha com dois ou mais aplicativos pergunta qual usar, e o que não corresponder abre com a associação de arquivos do Windows)
dialog-settings-category-viewer = Visualizador
settings-viewer-description = Registre o aplicativo somente de exibição com o qual a tecla V abre o arquivo selecionado. Argumentos podem vir depois do caminho do executável (o caminho do arquivo a abrir é acrescentado automaticamente).
settings-viewer-rules-label = Regras por extensão (verificadas de cima para baixo; vale a primeira linha correspondente, e uma linha com dois ou mais aplicativos pergunta qual usar)
settings-viewer-rules-unset = (não definido)
settings-viewer-command-label = Aplicativo visualizador quando nada corresponde
settings-viewer-browse = Procurar...
settings-viewer-browse-title = Selecionar um aplicativo visualizador
dialog-settings-category-diff = Comparação
settings-diff-description = Escolha a ferramenta externa que recebe os dois arquivos (ou pastas) de "Comparar com ferramenta de comparação". Argumentos podem vir depois do caminho do executável (os dois caminhos são acrescentados no fim, o da esquerda e depois o da direita).
settings-diff-command = Comando da ferramenta de comparação
settings-diff-browse = Procurar...
settings-diff-browse-title = Selecionar uma ferramenta de comparação
settings-diff-hint = Quando vazio, o WinMerge é detectado automaticamente.
settings-diff-detected = Detectado: { $path }
settings-diff-not-detected = Detectado: não encontrado
settings-executable-browse-filter-exe = Executáveis
settings-executable-browse-filter-all = Todos os arquivos
dialog-settings-category-user-commands = Comandos do usuário
settings-user-commands-description = Registre comandos externos listados pelo iniciador de comandos do usuário. A ordem daqui é a ordem no iniciador. Eles também podem aparecer nos menus de clique com o botão direito.
settings-user-commands-threshold-label = Confirmar a partir deste número de execuções (padrão { $default }; 0 = nunca)
settings-user-commands-btn-add = Adicionar...
settings-user-commands-btn-edit = Editar...
settings-user-commands-unnamed = (sem nome)
dialog-settings-category-keybindings = Atribuição de teclas
dialog-settings-category-advanced = Avançado
dialog-settings-category-config-list = Todas as opções
settings-keybindings-filter = Filtro:
settings-keybindings-col-command = Comando
settings-keybindings-col-keys = Teclas
settings-keybindings-col-default = Padrão
settings-keybindings-keys-of = Teclas de "{ $name }"
settings-keybindings-btn-add = Adicionar...
settings-keybindings-btn-remove = Remover
settings-keybindings-btn-reset = Redefinir
settings-keybindings-btn-reset-all = Redefinir tudo
settings-keybindings-note = As alterações valem assim que você clica em OK. Não é preciso reiniciar.
settings-keybindings-scope-list = (só na lista)
settings-keybindings-scope-tree = (só na árvore)
dialog-settings-category-command-bar = Barra de comandos
settings-command-bar-filter = Buscar:
settings-command-bar-btn-add-primary = Adicionar à barra
settings-command-bar-btn-add-overflow = Adicionar ao menu "…"
settings-command-bar-layout = Ordem (abaixo do divisor: menu "…"):
settings-command-bar-btn-up = Mover para cima
settings-command-bar-btn-down = Mover para baixo
settings-command-bar-btn-remove = Remover
settings-command-bar-btn-separator = Inserir separador
settings-command-bar-btn-reset = Redefinir para o padrão
settings-command-bar-note = As alterações valem assim que você clica em OK. Não é preciso reiniciar.
settings-command-bar-boundary-row = ▼ Abaixo daqui: menu "…" ▼
settings-command-bar-separator-row = ──── Separador ────
settings-config-list-filter = Filtro:
settings-config-list-col-key = Chave
settings-config-list-col-value = Valor
settings-config-list-col-state = Estado
settings-config-list-btn-apply = Definir
settings-config-list-btn-reset = Redefinir para o padrão
settings-config-list-btn-open = Abrir página
settings-config-list-state-default = Padrão
settings-config-list-state-set = Definido
settings-config-list-state-edited = Editado
settings-config-list-default = (padrão: { $value })
settings-config-list-unset = (não definido)
settings-config-list-count = { $count ->
    [one] { $count } item
   *[other] { $count } itens
}
settings-config-list-kind-bool = Tipo: booleano (true / false)
settings-config-list-kind-int = Tipo: inteiro ({ $min } a { $max })
settings-config-list-kind-str = Tipo: texto
settings-config-list-kind-enum = Opções: { $values }
settings-config-list-kind-literal = Tipo: valor TOML (p. ex. ["a", "b"])
settings-config-list-kind-table = Tipo: matriz de tabelas
settings-config-list-hint-owner = Esta chave é editada na página "{ $category }".
settings-config-list-hint-table = Esta chave é editada em uma tela própria.
settings-config-list-reject-number = Digite um número inteiro.
settings-config-list-reject-range = Digite um valor de { $min } a { $max }.
settings-config-list-reject-candidate = Não é uma das opções.
settings-config-list-reject-read-only = Esta chave não pode ser editada aqui.
settings-config-list-reject-literal = Valor TOML inválido: { $reason }
settings-config-list-reject-invalid = Este valor não foi aceito: { $reason }
settings-config-list-reject-dropped = O valor foi descartado quando as configurações foram lidas de novo.
settings-config-list-reject-ignored = Este valor não é válido e volta ao comportamento padrão.
keybinding-edit-title = Atribuir uma tecla
keybinding-edit-command = Comando: { $name }
keybinding-edit-first = Primeira tecla:
keybinding-edit-second = 2ª tecla (opcional):
keybinding-edit-clear = Limpar
keybinding-edit-scope = Vale em:
keybinding-scope-both = Na lista e na árvore
keybinding-scope-list-only = Só na lista
keybinding-scope-tree-only = Só na árvore
keybinding-scope-list-intrinsic = Na lista (comando só da lista)
keybinding-scope-tree-intrinsic = Na árvore (comando só da árvore)
keybinding-edit-prompt = Pressione a tecla a atribuir. Adicione uma segunda tecla para formar uma sequência de duas teclas.
keybinding-edit-reserved = Não é possível atribuir esta tecla. Ela é reservada para a pesquisa incremental, os modos de entrada ou os comandos da janela.
keybinding-edit-escape-second = Esc não pode ser a segunda tecla. Ele cancela uma sequência de duas teclas.
keybinding-edit-unsupported = Não é possível atribuir esta tecla.
keybinding-edit-replaces = Atualmente atribuída a { $names }. Clique em OK para substituir.
keybinding-edit-replaces-item = { $name } ({ $keys })
keybinding-edit-replaces-separator = { ", " }
keybinding-edit-already = Esta tecla já está atribuída a este comando.
keybinding-edit-free = Esta tecla está livre. Clique em OK para atribuí-la.
launch-rule-edit-title-add = Adicionar regra
launch-rule-edit-title-edit = Editar regra
launch-rule-edit-label-patterns = Nomes de arquivo a corresponder
launch-rule-edit-label-command = Aplicativos a iniciar (um por linha)
launch-rule-edit-browse-title = Selecionar o aplicativo desta regra
launch-rule-edit-error-required = Os nomes de arquivo e o aplicativo são obrigatórios
launch-rule-edit-hint-example = Exemplo: *.log;*.txt
launch-rule-edit-hint-mask = Padrões com * ou ? são máscaras comparadas com o nome inteiro do arquivo, e ponto e vírgula separa várias delas.
launch-rule-edit-hint-substring = Sem eles, os padrões correspondem em qualquer parte, inclusive ponto e vírgula; m/…/ é uma expressão regular, como no filtro rápido.
launch-rule-edit-hint-multiple = Escreva um aplicativo por linha. Com dois ou mais, um menu pergunta com qual abrir o arquivo.
user-command-edit-title-add = Adicionar comando do usuário
user-command-edit-title-edit = Editar comando do usuário
user-command-edit-label-name = Nome de exibição
user-command-edit-label-alias = Alias (opcional; a palavra em inglês usada na paleta de comandos e na atribuição de teclas)
user-command-edit-label-program = Executável
user-command-edit-label-steps = Etapas (nomes de comandos internos, separados por espaço; no lugar de um programa)
user-command-edit-label-args = Argumentos (macros disponíveis)
user-command-edit-label-workdir = Diretório de trabalho (opcional)
user-command-edit-label-patterns = Mostrar só para estes nomes de arquivo (opcional, p. ex. *.png;*.jpg)
user-command-edit-label-when = Mostrar só quando os itens corresponderem (opcional, p. ex. type:image size:<10MB)
user-command-edit-dropped-tokens = Estas condições não podem ser usadas para mostrar ou ocultar um comando externo e serão ignoradas: { $tokens }. (Não estão disponíveis condições que precisam ler o conteúdo dos arquivos ou percorrer subpastas, condições que se referem a etiquetas e condições que definem o escopo da pesquisa (in: / exclude:).) Salvar mesmo assim?
user-command-edit-unreadable-tokens = A condição de exibição tem um valor que não pode ser lido: { $tokens }. Corrija-o (p. ex. size:<10MB / after:2026-01-01 / type:image)
user-command-edit-label-per-item = Executar uma vez por item marcado
user-command-edit-label-context-menus = Mostrar nos menus de clique com o botão direito (opcional)
user-command-scope-item = Em um item
user-command-scope-background = No espaço vazio
user-command-scope-tree = Na árvore de pastas
user-command-scope-tab = Em uma guia
user-command-edit-browse-title = Selecionar um executável
user-command-edit-error-required = O nome de exibição é obrigatório
user-command-edit-error-program-or-steps = Informe um programa ou etapas, não os dois
user-command-edit-error-steps-with-launch-options = Etapas não podem ser combinadas com argumentos, diretório de trabalho ou execução por item
user-command-alias-malformed = Use letras minúsculas, dígitos e hifens no alias (p. ex. win-merge)
user-command-alias-builtin = Esse alias já é usado por um comando interno
user-command-alias-duplicate = Esse alias já é usado por outro comando do usuário
user-command-alias-out-of-band = Há registros demais para dar um alias a este
user-command-step-unknown = A etapa "{ $name }" não é um comando interno
user-command-step-not-runnable = A etapa "{ $name }" não pode ser executada pelo nome
user-command-edit-macro-legend = Macros disponíveis (as aspas são automáticas):
user-command-macro-full-path = Caminho completo do item com o foco
user-command-macro-name = Nome do item com o foco
user-command-macro-dir = Pasta atual
user-command-macro-marked = Todos os itens marcados
user-command-macro-other-pane = Pasta do outro painel
user-command-macro-other-full-path = Item do outro painel (caminho completo)
user-command-macro-other-name = Nome do item do outro painel
user-command-macro-other-stem = Nome do item do outro painel sem extensão
user-command-macro-other-marked = Todos os itens marcados no outro painel
user-command-macro-input = Texto digitado na execução
user-command-macro-app-dir = Pasta do NextFiler
user-command-edit-macro-legend-env = %NAME% — Variável de ambiente
dialog-settings-category-watch = Atualização
settings-watch-description = A pasta que você está exibindo é monitorada, então arquivos criados, excluídos ou renomeados por outros programas aparecem sozinhos. Campos vazios mantêm os padrões. Para parar as atualizações por um tempo, use Pausar atualização automática no menu Exibir (não é salvo).
settings-watch-debounce-label = Agrupar alterações por (milissegundos; vazio para o padrão, { $min }-{ $max })
settings-watch-max-items-label = Parar a atualização automática em pastas com pelo menos este número de itens (vazio ou 0 para sem limite)
settings-watch-excludes-label = Pastas a deixar sem monitorar (uma por linha; * e ? são permitidos; uma pasta e tudo que está dentro dela)
settings-watch-close-tab-label = Fechar a guia quando a pasta exibida deixar de existir (desativado: ir para a pasta pai existente mais próxima)
toast-tab-closed-folder-gone = Guia fechada porque { $name } não existe mais
toast-tab-locked = Esta guia está bloqueada e não pode ser fechada.
toast-tab-move-last = Não é possível mover a última guia de um painel
dialog-settings-category-navigation = Cursor
settings-navigation-wrap-cursor = Para cima / Para baixo no fim da lista vai para o outro extremo
settings-navigation-side-arrow-go-up = Esquerda no painel esquerdo / Direita no painel direito vai para a pasta pai
settings-navigation-root-backspace-drives = Backspace em um local sem pasta pai abre a lista de unidades
settings-navigation-blank-dblclick-go-up = Clique duplo no espaço vazio da lista para ir à pasta pai
dialog-settings-category-tab = Guias
settings-tab-new-tab-label = Novas guias abrem em
settings-tab-new-tab-current = Pasta atual
settings-tab-new-tab-home = Início
settings-tab-new-tab-find-existing = Alternar para a guia existente em vez de abrir uma duplicada
settings-tab-new-tab-position-label = Novas guias são adicionadas
settings-tab-new-tab-position-end = No final (padrão)
settings-tab-new-tab-position-adjacent = Ao lado da guia ativa
settings-tab-close-focus-label = Guia a ativar depois de fechar uma guia
settings-tab-close-focus-right = A guia da direita (padrão)
settings-tab-close-focus-left = A guia da esquerda
settings-tab-close-focus-first = A primeira guia
settings-tab-close-focus-last = A última guia
settings-tab-close-focus-recent = A guia ativa mais recentemente
settings-tab-remember-drive-dirs = Ao trocar de unidade, voltar à última pasta aberta nela
dialog-settings-category-startup = Inicialização
settings-startup-label = Onde abrir na inicialização
settings-startup-restore = Restaurar a sessão anterior
settings-startup-folder = Abrir uma pasta fixa
settings-startup-home = Abrir o Início
settings-startup-browse = Procurar...
settings-startup-register-check = Iniciar o NextFiler quando eu entrar no Windows
settings-startup-tray-check = Fechar e minimizar para a área de notificação (mostra um ícone)
settings-startup-hotkey-label = Atalho global para trazer o NextFiler para a frente
settings-startup-hotkey-note = Combine com Ctrl ou Alt (Shift sozinho não pode ser registrado). Pressione Backspace para limpar. O modificador da pesquisa incremental + letra (Ctrl+Shift+letra por padrão) é reservado.
settings-startup-hotkey-invalid-modifier = Ctrl ou Alt é obrigatório (Shift sozinho tomaria a digitação de outros aplicativos). Isto não será registrado.
settings-startup-hotkey-invalid-reserved = Esta combinação é reservada (modificador da pesquisa incremental + letra, Alt+F4, ...). Isto não será registrado.
settings-startup-hotkey-invalid-key = Esta tecla não pode ser gravada nas configurações (teclado numérico, teclas de símbolos, ...). Isto não será registrado.
settings-startup-register-failed = Não foi possível alterar o registro de inicialização: {$message}
dialog-settings-category-explorer-integration = Explorador
settings-explorer-integration-description = Adiciona "Abrir com NextFiler" ao menu exibido ao clicar com o botão direito em uma pasta, em uma unidade ou na área vazia de uma pasta no Explorador de Arquivos. Ao escolhê-lo, esse local abre em uma nova guia do NextFiler, que é iniciado se não estiver em execução. O registro vale só para a sua conta de usuário e não exige direitos de administrador. No Windows 11, ele aparece em "Mostrar mais opções". Se você mover o executável do NextFiler, clique em OK aqui de novo para registrar o novo local.
settings-explorer-integration-enabled = Adicionar ao menu de contexto do Explorador de Arquivos
settings-explorer-integration-failed = Não foi possível alterar o registro do menu de contexto do Explorador de Arquivos: {$message}
shell-context-menu-verb = Abrir com NextFiler
dialog-settings-category-file-operations = Operações de arquivo
dialog-settings-category-file-operations-acl = Permissões
dialog-settings-category-file-operations-timestamps = Data e hora
dialog-settings-category-file-operations-parallel = Execução paralela
dialog-settings-category-file-operations-verify = Verificação
dialog-settings-category-file-operations-attention = Avisos
dialog-settings-category-file-operations-virtual-trash = Lixeira virtual
settings-file-operations-description = Escolha como copiar e mover tratam o controle de acesso (permissões NTFS). Os dois padrões seguem o Windows. Alterar uma configuração reescreve as permissões dos itens transferidos assim que a transferência termina. Isso vale apenas em unidades locais (dentro de uma unidade ou entre duas); locais de nuvem e de rede o ignoram. Mover para outra unidade usa as permissões da pasta de destino, a menos que você escolha manter as da origem.
settings-file-operations-copy-acl-label = Permissões em cópias e duplicatas
settings-file-operations-copy-acl-inherit = Herdar da pasta de destino (igual ao Windows)
settings-file-operations-copy-acl-preserve = Manter as permissões da origem
settings-file-operations-move-acl-label = Permissões após mover
settings-file-operations-move-acl-keep = Manter as permissões na mesma unidade (igual ao Windows)
settings-file-operations-move-acl-reinherit = Herdar novamente da pasta de destino
settings-file-operations-move-acl-preserve = Manter as permissões da origem, também ao mover para outra unidade
settings-file-operations-preserve-dir-timestamps = Manter as datas de modificação das pastas ao copiar e mover
settings-file-operations-preserve-dir-timestamps-description = Define a data de modificação de cada pasta transferida de volta como a da pasta de origem. Quando desativado, ela passa a ser o momento em que o conteúdo foi gravado. Se você mesclar em uma pasta que já existe, a data de modificação dessa pasta também recebe a da origem. Locais na nuvem e remotos seguem esta opção apenas onde permitem alterar datas.
settings-timestamps-tolerance-label = Tolerância da data de modificação (segundos)
settings-timestamps-tolerance-description = Trata duas datas de modificação como iguais quando diferem em no máximo esta quantidade de segundos. Deixe em branco para 2 segundos; digite 0 para comparar com exatidão. Pen drives USB (FAT / exFAT) e arquivos compactados guardam datas em passos de 2 segundos, e uma ida e volta pela nuvem arredonda a parte menor que um segundo, de modo que arquivos idênticos continuam aparecendo como "mais recentes" sem isso. Vale para Marcar por comparação de pastas, Sincronizar pastas e para o marcador "mais recente" na confirmação de substituição — não para a política autônoma "manter o mais recente".
settings-parallel-check = Executar ao mesmo tempo operações em unidades não relacionadas
settings-parallel-description = Quando ativado, cópias, movimentações, duplicações, compactações e extrações cuja origem e cujo destino estão em unidades totalmente diferentes (ou em compartilhamentos de rede ou contas na nuvem diferentes) são executadas ao mesmo tempo. Operações que usam a mesma unidade continuam sendo executadas uma após a outra, como antes. Isso pode ser mais rápido entre SSDs ou em uma rede, mas em um disco rígido pode ser mais lento, porque a cabeça de leitura/gravação precisa procurar mais, por isso fica desativado por padrão. O tipo da unidade nunca é detectado automaticamente.
settings-verify-check = Verificar as cópias depois que terminarem (padrão)
settings-verify-move-check = Verificar as movimentações antes de excluir a origem (padrão)
settings-verify-description = Depois que uma cópia termina, a origem e a cópia são lidas novamente e comparadas com SHA-256. Qualquer item que não coincida aparece na lista exibida quando a operação termina. Você pode ativar ou desativar isso para uma única cópia na caixa de diálogo de destino. Leva aproximadamente o mesmo tempo que reler os arquivos, por isso fica desativado por padrão. A verificação de uma movimentação é decidida pela segunda opção: em uma movimentação entre unidades ou nuvens, o item é copiado, comparado e a origem só é excluída para os itens que coincidem. Uma movimentação dentro da mesma unidade não regrava o conteúdo, portanto não é verificada.
settings-attention-flash-check = Piscar o botão da barra de tarefas quando a janela não estiver em primeiro plano
settings-attention-restore-check = Restaurar a janela se ela estiver minimizada
settings-attention-description = Chama sua atenção para a janela quando todas as operações de arquivo terminam, ou quando uma operação para no meio para esperar sua resposta, como uma confirmação de substituição ou a senha de um arquivo compactado. O piscar para quando você traz a janela para a frente. Cada janela é avaliada por si só, e uma sequência de comandos interna avisa uma única vez, quando o último passo termina. As duas opções ficam desativadas por padrão.
settings-virtual-trash-description = Guarda por um tempo os itens que você exclui de locais sem Lixeira (compartilhamentos de rede, unidades removíveis, SFTP/FTP, WebDAV, S3 e assim por diante), para que Desfazer possa trazê-los de volta. Uma alteração vale para as exclusões feitas a partir de então.
settings-virtual-trash-days-label = Dias para manter
settings-virtual-trash-days-description = Deixe vazio para o padrão de { $default } dias. 0 desativa a Lixeira virtual, e então excluir de um local sem Lixeira é permanente como antes. O máximo é { $max } dias. Os itens que passaram do prazo são removidos na próxima vez que algo for guardado.
settings-virtual-trash-max-label = Limite de tamanho por exclusão (MB)
settings-virtual-trash-max-description = Deixe vazio para o padrão de { $default } MB (de 1 a { $max } MB). Uma exclusão cujo total ultrapasse esse limite é interrompida sem excluir nada e indica Shift+Delete (exclusão permanente).
dialog-settings-category-confirm-automation = Confirmações
dialog-settings-category-confirm-before = Antes de agir
dialog-settings-category-unmarked = Sem marcas
dialog-settings-category-confirm-unattended = Autônomo
settings-confirm-before-description = Escolhe quais tipos de operação param e perguntam antes de começar.
settings-confirm-before-copy = Perguntar antes de começar uma cópia
settings-confirm-before-move = Perguntar antes de começar uma movimentação
settings-confirm-before-delete = Perguntar antes de excluir para a Lixeira
settings-confirm-before-delete-permanent = Perguntar antes de excluir permanentemente (sem Lixeira)
settings-confirm-before-ask-destination = Perguntar para onde copiar ou mover (painel oposto como predefinição)
settings-confirm-before-checks-description = As duas opções de exclusão vêm ativadas por padrão; desativar uma faz essa exclusão ser executada sem perguntar. Copiar e mover também perguntam ao arrastar e soltar e ao colar, mas nunca na transferência de restauração do Desfazer. Duplicar vários itens só pergunta quando copiar está ativado.
settings-confirm-before-unmarked-label = Quando uma tecla de operação é pressionada sem nada marcado
settings-confirm-before-unmarked-operate = Agir sobre o item sob o cursor (padrão)
settings-confirm-before-unmarked-mark = Marcar o item sob o cursor (não agir)
settings-confirm-before-unmarked-nothing = Não fazer nada
settings-confirm-before-unmarked-description = Vale para as operações que agem sobre os itens marcados: copiar, mover, excluir, compactar, extrair. Com "Marcar o item sob o cursor", a primeira pressão o marca e a segunda executa a operação. Os comandos que olham apenas o item sob o cursor, e os que agem sobre um nó da árvore, não mudam.
settings-confirm-automation-description = Escolhe se deve perguntar quando é encontrado um item com o mesmo nome. O padrão é o comportamento atual: pergunta todas as vezes.
settings-confirm-automation-unattended-label = Modo autônomo (o que fazer quando um item tem o mesmo nome)
settings-confirm-automation-unattended-off = Perguntar (padrão)
settings-confirm-automation-unattended-overwrite = Substituir sem perguntar
settings-confirm-automation-unattended-skip = Ignorar sem perguntar
settings-confirm-automation-unattended-keep-both = Manter ambos sem perguntar
settings-confirm-automation-unattended-newer = Manter o mais recente sem perguntar
settings-confirm-automation-unattended-description = Qualquer opção diferente de "Perguntar" executa cópias e movimentações direto com a ação escolhida, sem a confirmação de substituição. Uma pasta que já existe no destino é mesclada, então a escolha vale para cada arquivo com o mesmo nome. A transferência de restauração do Desfazer sempre pergunta, seja qual for esta configuração. Com "Manter ambos", o Windows decide o novo nome nas transferências dentro deste PC, enquanto locais na nuvem e remotos recebem o sufixo "~1". Com "Manter o mais recente", os itens cuja data de modificação é desconhecida são ignorados.
dialog-settings-category-icons = Ícones
settings-icons-description = Escolha como os ícones são procurados. Os ícones simples vêm só da extensão do nome e dos atributos do arquivo, então nada é lido do próprio arquivo e os caminhos de rede nunca fazem você esperar. Em troca, sobreposições como a seta de atalho não são desenhadas, e os executáveis mostram um ícone compartilhado em vez do que está embutido neles.
settings-icons-mode-label = Procurar ícones
settings-icons-mode-normal = Normalmente (ler cada item)
settings-icons-mode-network-simple = Simples só para caminhos de rede
settings-icons-mode-simple = Sempre simples
settings-icons-timeout-label = Quando uma busca demorar mais que isso, usar ícones simples nessa unidade ou compartilhamento daí em diante (milissegundos; em branco ou 0 para desativar, { $min }-{ $max })
settings-icons-extensions-label = Extensões que sempre usam ícones simples (uma por linha; exe ou .exe)
dialog-settings-category-migemo = Pesquisa incremental
settings-isearch-match-substring = Corresponder em qualquer parte do nome (trecho)
settings-migemo-description = Permite que a pesquisa incremental encontre nomes de arquivo em japonês digitados em romaji (kessan encontra 決算資料.xlsx). Nenhum dicionário vem incluído, então aponte para um arquivo que você obteve separadamente. Até lá, a pesquisa corresponde apenas a letras ASCII.
settings-migemo-enabled = Usar migemo
settings-migemo-dict-label = Arquivo de dicionário
settings-migemo-browse = Procurar...
settings-migemo-browse-title = Selecionar um arquivo de dicionário do migemo
settings-migemo-browse-filter-all = Todos os arquivos
settings-migemo-status-disabled = Status: nenhum dicionário configurado (corresponde apenas a letras ASCII)
settings-migemo-status-loading = Status: carregando o dicionário...
settings-migemo-status-ready = Status: dicionário carregado ({ $count } leituras)
settings-migemo-status-failed = Status: não foi possível carregar o dicionário ({ $reason })
dialog-settings-category-search = Índice
settings-search-everything-check = Usar o Everything para pesquisar em pastas locais
settings-search-everything-status-running = Status: o Everything { $version } está em execução
settings-search-everything-status-missing = Status: o Everything não está em execução. As pesquisas percorrem as pastas como antes.
settings-search-everything-description = Quando o voidtools Everything está em execução, as pesquisas dentro de uma pasta local são respondidas pelo índice dele em vez de percorrer a árvore de pastas, o que é bem mais rápido em unidades grandes. Os resultados são os mesmos; pastas que o Everything não indexa (unidades de rede, pastas excluídas) e condições que ele não consegue expressar (content:, empty:folders, curingas contendo `;` ou `[`, expressões regulares m/…/) voltam automaticamente a ser percorridas.
settings-theme-label = Tema
settings-theme-system = Sistema
settings-theme-light = Claro
settings-theme-dark = Escuro
settings-theme-effects-label = Efeitos de renderização
settings-theme-effects-backdrop = Usar fundos translúcidos (Mica e Acrylic)
settings-theme-effects-animations = Usar animações
settings-theme-effects-description = Desmarcar uma caixa pinta os fundos de forma opaca e para os esmaecimentos ao passar o mouse e o indicador de carregamento das guias. Use onde houver falhas de desenho, ou pela Área de Trabalho Remota. Marcada, ainda respeita o Alto Contraste e a configuração de animação do Windows.
settings-font-family-label = Fonte
settings-font-size-label = Tamanho
settings-bookmarks-btn-add = Adicionar
settings-bookmarks-cascade = Expandir como menu em cascata
settings-bookmarks-alias = Alias:
settings-bookmarks-alias-title = Alias
settings-bookmarks-alias-invalid = Espaços e \ / : não são permitidos, e um alias não pode começar com $ ou ~ (até 64 caracteres). Digite /nome na barra de endereços para abri-lo.
settings-bookmarks-alias-duplicate = Outro favorito já usa este alias (maiúsculas e minúsculas são ignoradas).
settings-bookmark-show-folder-bar = Mostrar barra de pastas
dialog-settings-category-mark-presets = Predefinições
settings-mark-presets-name-label = Nome
settings-mark-presets-pattern-label = Padrão
settings-mark-presets-btn-save = Salvar
settings-mark-presets-hint = Os padrões registrados aqui podem ser chamados em Marcar por predefinição. Digite um nome e pressione Salvar para adicionar um; um nome existente é substituído. A ordem aqui é a ordem no menu.
settings-mark-presets-syntax = O formato é [opções] padrão. -D somente pastas / -F somente arquivos / -U limpar marcas / -! inverter marcas / -- fim das opções. Escreva m/…/ para uma expressão regular (maiúsculas e minúsculas são ignoradas; use (?-i) para diferenciá-las).
dialog-settings-category-saved-filters = Predefinições
settings-saved-filters-name-label = Nome
settings-saved-filters-query-label = Condição
settings-saved-filters-hint = As condições registradas aqui podem ser chamadas em Filtrar por predefinição, Pesquisar com filtro salvo e Copiar filtrados, Mover filtrados e Excluir com filtro salvo. Digite um nome e pressione Salvar para adicionar uma; um nome existente é substituído. A ordem aqui é a ordem na lista.
settings-saved-filters-syntax = A condição usa a mesma sintaxe do filtro rápido / pesquisa (por exemplo, *.jpg size:>=1MB after:2026-01-01). Se o formato é válido é avaliado quando ele é usado.
dialog-settings-category-global-hide = Sempre ocultos
settings-global-hide-description = Arquivos e pastas cujos nomes correspondem a estes padrões ficam de fora da lista e da árvore em todas as pastas. Só contam correspondências do nome inteiro (desktop.ini não oculta xdesktop.ini.bak). Para ver tudo por um tempo, use "Suspender padrões sempre ocultos" no menu Exibir (não é salvo).
settings-global-hide-patterns-label = Nomes a ocultar sempre (um por linha; * e ? são permitidos; maiúsculas e minúsculas são ignoradas)
dialog-settings-category-settings-transfer = Backup
settings-transfer-description = Reúne suas configurações (config.toml, etiquetas de arquivo e conjuntos de guias) em um único zip para levar a outro computador ou restaurar depois. A atribuição de teclas faz parte do config.toml. As credenciais de nuvem e de conexão não são incluídas, porque só podem ser descriptografadas neste computador. O que é exportado são as configurações salvas (pressione OK antes para salvar as alterações feitas nesta caixa de diálogo).
settings-transfer-export-button = Exportar...
settings-transfer-import-button = Importar...
settings-transfer-location-label = Local do arquivo de configurações
settings-transfer-export-title = Exportar configurações
settings-transfer-import-title = Importar configurações
settings-transfer-filter-archive = Arquivo compactado de configurações (*.zip)
settings-transfer-export-done = Configurações exportadas.
    { $path }
settings-transfer-import-confirm = Suas configurações atuais serão substituídas pelo conteúdo do arquivo compactado selecionado.

    Incluído: { $files }
    Exportado: { $exported } (NextFiler { $version })

    Uma geração do conteúdo anterior é mantida ao lado dele com o sufixo .preimport. Continuar?
settings-transfer-import-runnable-header = O arquivo também define estes programas e locais. O NextFiler os executa ou abre por conta própria, então importe o arquivo somente se confiar na origem dele:
settings-transfer-runnable-open-rule = Abrir com
settings-transfer-runnable-viewer = Visualizador
settings-transfer-runnable-editor = Editor de texto
settings-transfer-runnable-diff = Comparação
settings-transfer-runnable-user-command = Comando do usuário
settings-transfer-runnable-migemo-dictionary = Dicionário do Migemo (lido ao iniciar)
settings-transfer-runnable-network-location = Local de rede (aberto ao iniciar)
settings-transfer-import-runnable-more = …e mais { $count }
settings-transfer-import-sign-in-header = O arquivo também altera o aplicativo para o qual o login na nuvem é direcionado. Se você entrar depois, esse aplicativo ganha acesso ao seu armazenamento. Se um aplicativo do Google Drive ou do Box aparecer na lista abaixo, esse serviço é desconectado assim que a importação termina; os outros serviços mudam na próxima inicialização e podem exigir que você entre novamente. Importe o arquivo somente se confiar na origem dele:
settings-transfer-import-done = Configurações importadas. Elas entram em vigor imediatamente, sem reiniciar o NextFiler.
settings-transfer-error-title = Exportar / Importar configurações
settings-transfer-error-nothing-to-export = Nenhum arquivo de configurações foi encontrado para exportar.
settings-transfer-error-destination-is-settings = O destino da exportação é um arquivo de configurações. Escolha outro nome (exportar para lá substituiria as próprias configurações de que você está fazendo backup).
    { $path }
settings-transfer-error-unreadable-content = Não foi possível ler { $file } dentro do arquivo compactado. Suas configurações não foram alteradas.
settings-transfer-error-not-archive = Não é possível ler o arquivo selecionado como um arquivo compactado de configurações do NextFiler. Escolha um zip gerado por Exportar.
settings-transfer-error-unsupported-format = Este arquivo compactado foi exportado por uma versão mais recente do NextFiler. Atualize o NextFiler para importá-lo.
settings-transfer-error-backup-failed = A importação foi cancelada porque não foi possível preservar as configurações atuais. Nada foi alterado.
    { $path }
settings-transfer-error-io = Falha ao ler ou gravar um arquivo.
    { $path }
op-goto-title = Ir para o local
shell-network = Rede
shell-recycle-bin = Lixeira
tree-home = Início
tree-section-pinned = Fixados
tree-section-tags = Etiquetas
tree-section-drives = Unidades
tree-section-cloud = Unidades na nuvem
tree-section-synced = Pastas sincronizadas
tree-section-wsl = WSL
tree-section-devices = Dispositivos
tree-sharepoint = SharePoint
tree-onedrive = OneDrive
tree-google-drive = Google Drive
tree-dropbox = Dropbox
tree-box = Box
tree-pcloud = pCloud
tree-onedrive-personal = OneDrive Pessoal
tree-onedrive-business = OneDrive Corporativo
home-section-recent = Arquivos recentes
home-empty = Nada para mostrar aqui
login-confirm-title = Login necessário
login-confirm-message = Você não está conectado a { $service }. Deseja entrar agora?
sharepoint-site-dialog-title = Adicionar site do SharePoint
sharepoint-site-url-label = URL do site:
sharepoint-site-name-label = Nome (opcional):
sharepoint-site-dialog-error-empty-url = Digite a URL do site do SharePoint.
menu-cloud-manage = Gerenciar conexões de nuvem(&C)...
cloud-connections-dialog-title = Gerenciar conexões de armazenamento na nuvem
cloud-connections-col-service = Serviço
cloud-connections-col-label = Nome
cloud-connections-col-path = Caminho / URL
cloud-connections-btn-add = Adicionar
cloud-connections-btn-edit = Editar
cloud-connections-btn-delete = Excluir
cloud-connection-edit-title-add = Adicionar conexão
cloud-connection-edit-title-edit = Editar conexão
cloud-connection-edit-label-url = URL:
cloud-connection-edit-label-name = Nome de exibição (opcional):
cloud-connections-service-sharepoint = SharePoint
cloud-connections-service-onedrive = OneDrive
cloud-connections-service-google-drive = Google Drive
cloud-connections-service-dropbox = Dropbox
cloud-connections-service-box = Box
cloud-connections-service-other = Outro
cloud-connection-edit-error-invalid-url = A URL não é reconhecida como um local de armazenamento na nuvem. Digite uma URL do SharePoint, OneDrive ou Dropbox, ou um caminho gdrive://, box:// ou pcloud://. Uma pasta que você pode abrir no NextFiler também pode ser adicionada com Alternar favorito.
cloud-connection-edit-error-empty-url = Digite uma URL.
cloud-connection-edit-error-duplicate = Este local já é um favorito.
menu-connection-manage = Gerenciar conexões(&N)...
connections-dialog-title = Gerenciar conexões
connections-col-protocol = Protocolo
connections-col-endpoint = Ponto de extremidade
connections-col-status = Status
connections-status-connected = Conectado
connections-status-disconnected = Não conectado
connections-btn-new = Nova
connections-btn-edit = Editar
connections-btn-disconnect = Desconectar
connections-btn-forget = Excluir
connections-new-sftp = SFTP...
connections-new-ftp = FTP / FTPS...
connections-new-webdav = WebDAV...
connections-new-s3 = S3 / compatível com S3...
connections-new-seafile = Seafile...
connections-new-mega = MEGA...
connections-forget-confirm-title = Excluir conexão salva
connections-forget-confirm-message = Excluir "{$endpoint}". As configurações da conexão, as credenciais salvas e o registro da chave do host / certificado do servidor confiáveis serão todos removidos. Isso não pode ser desfeito. Excluir?
connections-error-forget-failed = Não foi possível excluir a conexão salva: {$message}
progress-operation-sync-scan = Procurando diferenças...
progress-operation-sync-apply = Sincronizando pastas...
sync-scan-progress = Diferenças encontradas: {$count}...
toast-sync-needs-dual = A sincronização de pastas exige a exibição de painel duplo
toast-sync-synthetic-view = Só é possível sincronizar pastas reais
toast-sync-shell-location = Não é possível sincronizar locais do shell
toast-sync-target-not-writable = Não é possível sincronizar porque o destino não permite gravação
toast-sync-no-differences = Nenhuma diferença encontrada
toast-sync-overlapping = A origem e o destino são a mesma pasta, ou um está dentro do outro
sync-preview-title = Sincronizar pastas
sync-preview-paths = {$source}  →  {$target}
sync-preview-mode = Modo:
sync-preview-mode-update = Atualizar (somente novos e ausentes)
sync-preview-mode-mirror = Espelhar (igualar a direita à esquerda)
sync-preview-col-action = Ação
sync-preview-col-path = Caminho
sync-preview-col-size = Tamanho
sync-preview-col-reason = Motivo
sync-preview-op-copy = → Copiar
sync-preview-op-overwrite = → Substituir
sync-preview-op-copy-back = ← Copiar
sync-preview-op-overwrite-back = ← Substituir
sync-preview-op-delete = Excluir
sync-preview-op-none = (nada)
sync-preview-op-keep-untrashable = Manter (sem Lixeira)
sync-preview-manual-mark = {" "}*
sync-preview-reason-source-only = Só à esquerda
sync-preview-reason-target-only = Só à direita
sync-preview-reason-content = Conteúdo diferente
sync-preview-reason-size = Tamanho diferente
sync-preview-reason-source-newer = Esquerda mais recente
sync-preview-reason-target-newer = Direita mais recente
sync-preview-reason-same = Igual
sync-preview-options = Comparar:
sync-preview-opt-ignore-date = Ignorar datas(&I)
sync-preview-opt-content = Comparar conteúdo (examina de novo)(&C)
sync-preview-row-forward = → À direita(&T)
sync-preview-row-reverse = ← À esquerda(&L)
sync-preview-row-skip = Deixar de fora(&X)
sync-preview-row-default = Padrão(&D)
sync-preview-folder = Pasta
sync-preview-summary = Para copiar: {$copies} / para excluir: {$deletes}
sync-preview-summary-back = {" "}/ da direita para a esquerda: {$count}
sync-preview-skipped-links = {" "}(links ignorados: {$count})
sync-preview-unreadable = {" "}/ pastas não lidas e não examinadas: {$count}
sync-preview-unreadable-files = {" "}/ arquivos não lidos (conteúdo não comparado): {$count}
sync-preview-untrashable = {" "}/ mantidos por não poderem ir para a Lixeira: {$count}
sync-preview-overwrite-no-copy = {" "}/ substituídos sem cópia porque a Lixeira virtual está desativada: {$count}
sync-preview-execute = Executar(&R)
toast-folder-size-no-target = Nenhum item selecionado para medir
toast-file-type-summary-none = Não há nada para resumir
toast-export-list-none = Não há nada para exportar
toast-export-list-done = { $count ->
    [one] { $count } item exportado
   *[other] { $count } itens exportados
} para { $file }
toast-export-list-partial = { $count ->
    [one] { $count } item exportado
   *[other] { $count } itens exportados
} para { $file } (pastas que não puderam ser lidas: { $unreadable }; o conteúdo delas não está incluído)
progress-operation-hash-files = Verificando arquivos...
progress-operation-fetch-for-diff = Obtendo arquivos para a ferramenta de comparação...
progress-operation-fetch-for-edit = Obtendo um arquivo para edição...
progress-operation-fetch-for-open = Obtendo o arquivo a abrir...
progress-operation-write-back = Carregando o arquivo editado...
toast-file-verify-no-files = Nenhum arquivo selecionado para verificar (pastas não são compatíveis)
file-verify-title = Verificar arquivos
op-create-checksum-title = Criar arquivo de soma de verificação
op-verify-checksum-title = Verificar com arquivo de soma de verificação
op-analyze-text-title = Detectar codificação do texto
op-convert-text-title = Converter codificação do texto
op-rotate-images-title = Girar imagens
file-verify-col-file = Arquivo
file-verify-col-item = Item
file-verify-col-value = Valor
file-verify-no-algorithm = {"—"}
file-verify-error = Não foi possível calcular: {$message}
file-verify-summary = { $files ->
    [one] Hash calculado para {$files} arquivo
   *[other] Hashes calculados para {$files} arquivos
}
file-verify-summary-failed = {" "}/ não lidos: {$count}
file-verify-summary-signature-trusted = {" "}/ assinaturas válidas: {$count}
file-verify-summary-signature-problem = {" "}/ assinaturas que precisam de revisão: {$count}
file-verify-summary-signature-unsigned = {" "}/ sem assinatura: {$count}
file-verify-summary-signature-skipped = {" "}/ As assinaturas só são verificadas em arquivos locais
file-verify-item-signature = Assinatura digital
file-verify-item-signature-kind = Tipo de assinatura
file-verify-item-signer = Assinado por
file-verify-item-issuer = Emitido por
file-verify-item-timestamp = Data e hora
file-verify-signature-trusted = ✓ Válida
file-verify-signature-none = Sem assinatura
file-verify-signature-not-applicable = Este formato não pode conter assinatura
file-verify-signature-malformed = ✗ Não é possível ler a assinatura
file-verify-signature-bad-digest = ✗ O arquivo foi modificado após ser assinado
file-verify-signature-untrusted-root = ✗ O certificado raiz não é confiável
file-verify-signature-distrusted = ✗ Definido explicitamente como não confiável
file-verify-signature-expired = ✗ O certificado expirou
file-verify-signature-revoked = ✗ O certificado foi revogado
file-verify-signature-revocation-unknown = ✗ Não foi possível determinar se o certificado foi revogado
file-verify-signature-not-trusted = ✗ Não confiável
file-verify-signature-unknown = ✗ Não foi possível verificar ({$code})
file-verify-signature-error = Não foi possível verificar: {$message}
file-verify-signature-catalog = Assinatura de catálogo (não incorporada ao próprio arquivo)
file-verify-changed-during-check = O arquivo mudou durante a verificação, então o resultado é inconclusivo
file-verify-identity-unknown = Não foi possível confirmar que o arquivo permaneceu inalterado durante a verificação
file-verify-expected-label = Valor esperado:
file-verify-verdict-match = ✓ Corresponde ao {$algorithm} de {$name}
file-verify-verdict-match-multiple = ✓ Corresponde ao {$algorithm} de {$count} arquivos selecionados
file-verify-verdict-mismatch = ✗ Não corresponde ao {$algorithm} de nenhum arquivo selecionado
file-verify-verdict-mismatch-partial = ✗ Não corresponde ao {$algorithm} de nenhum arquivo que pôde ser verificado (não verificados: {$count})
file-verify-verdict-unverifiable = Nenhum arquivo pôde ser verificado (não verificados: {$count})
file-verify-verdict-unrecognized = Não é um valor de hash reconhecível (MD5 tem 32, SHA-1 tem 40, SHA-256 tem 64 dígitos hexadecimais)
file-verify-copy = Copiar(&C)
file-verify-copy-all = Copiar tudo(&A)
progress-operation-create-checksum = Criando arquivo de soma de verificação...
progress-operation-verify-checksum = Verificando com arquivo de soma de verificação...
progress-operation-analyze-text = Detectando codificação do texto...
progress-operation-convert-text = Convertendo codificação do texto...
progress-operation-rotate-images = Girando imagens...
checksum-create-title = Criar arquivo de soma de verificação
checksum-create-targets = { $count ->
    [one] {$count} arquivo
   *[other] {$count} arquivos
}
checksum-create-format-label = Formato:
checksum-create-mode-label = Saída:
checksum-create-mode-combined = Um arquivo para todos(&O)
checksum-create-mode-per-file = Um arquivo por arquivo(&E)
checksum-create-name-label = Arquivo(&N):
toast-checksum-no-files = Nenhum arquivo selecionado (pastas não são incluídas)
toast-checksum-create-unsupported = Não é possível criar somas de verificação nesta pasta
toast-checksum-create-link = Não é possível incluir links: {$name}
toast-checksum-verify-unsupported = Não é possível verificar com um arquivo de soma de verificação neste local
toast-checksum-created = { $count ->
    [one] {$count} arquivo de soma de verificação criado
   *[other] {$count} arquivos de soma de verificação criados
}
toast-checksum-sfv-unrepresentable = O SFV não pode armazenar nomes que começam com ";"
toast-checksum-sfv-backslash-newline = O SFV não pode armazenar nomes que contêm "\" ou quebras de linha
toast-checksum-sfv-trailing-space = O SFV não pode armazenar nomes que terminam com espaço
toast-checksum-slash = Arquivos de soma de verificação não podem armazenar nomes que contêm "/"
toast-checksum-per-file-unplaceable = Arquivos cujos nomes contêm ":" ou "\" não podem ter um arquivo de soma de verificação cada
toast-checksum-combined-name-invalid = Este nome de saída não pode ser usado (por exemplo "/", "\" ou ":")
checksum-verify-title = Verificar com arquivo de soma de verificação
checksum-verify-col-status = Resultado
checksum-verify-col-source = Arquivo de soma de verificação
checksum-verify-col-file = Arquivo
checksum-verify-col-algorithm = Algoritmo
checksum-verify-status-match = ✓ OK
checksum-verify-status-mismatch = ✗ Divergente
checksum-verify-status-missing = Ausente
checksum-verify-status-unreadable = Ilegível: {$message}
checksum-verify-status-unreadable-plain = Ilegível
checksum-verify-status-unresolvable = Não é possível resolver o local
checksum-verify-status-ambiguous = Vários itens têm este nome
checksum-verify-source-read-failed = Não é possível ler o arquivo de soma de verificação: {$message}
checksum-verify-source-too-large = Grande demais para ser um arquivo de soma de verificação
checksum-verify-source-no-entries = Nenhuma linha legível (há suporte para SHA-256 / SHA-1 / MD5 / SFV)
checksum-verify-summary = OK: {$matched}, divergentes: {$mismatch}, ausentes: {$missing}, ilegíveis: {$unreadable}
checksum-verify-summary-unresolvable = {", "}não resolvidos: {$count}
checksum-verify-summary-unreadable-lines = {" / "}linhas ilegíveis: {$count}
checksum-verify-copy = Copiar resultados(&C)
text-convert-title = Converter codificação / quebras de linha do texto
text-convert-col-name = Arquivo
text-convert-col-encoding = Codificação
text-convert-col-eol = Fim de linha
text-convert-col-sample = Início
text-convert-col-status = Status
text-convert-source-label = Origem das linhas selecionadas(&S):
text-convert-source-detected = Conforme detectado
text-convert-target-label = Converter para(&T):
text-convert-eol-label = Fim de linha(&L):
text-convert-eol-keep = Manter como está
text-convert-eol-none = Nenhuma
text-convert-eol-mixed = Mistas
text-convert-keep-backup = Manter o arquivo original como .bak(&B)
text-convert-status-convert = Converter
text-convert-status-unchanged = Inalterado
text-convert-status-binary = Ignorado (binário)
text-convert-status-undetectable = Ignorado (não é possível detectar)
text-convert-status-too-large = Ignorado (grande demais)
text-convert-status-unreadable = Ignorado (não é possível ler: {$reason})
text-convert-summary = Converter {$convert} - Inalterados {$unchanged} - Ignorados {$excluded}
toast-text-convert-unsupported = Não é possível converter nesta pasta
toast-text-convert-no-files = Nenhum arquivo para converter
toast-text-converted = { $count ->
    [one] {$count} arquivo convertido
   *[other] {$count} arquivos convertidos
}
toast-image-rotate-no-images = Nenhuma imagem que possa ser girada (JPEG, PNG, BMP) está selecionada
toast-image-rotate-unsupported = As imagens só podem ser giradas em pastas locais
toast-image-rotate-link = Não é possível girar links: {$name}
toast-image-rotated = { $count ->
    [one] {$count} imagem girada
   *[other] {$count} imagens giradas
}
toast-image-rotated-reencoded = { $count ->
    [one] {$count} imagem recodificada e girada
   *[other] {$count} imagens recodificadas e giradas
}
toast-image-rotate-skipped-format = { $count ->
    [one] {$count} arquivo ignorado
   *[other] {$count} arquivos ignorados
}: formato sem suporte
confirm-image-reencode-title = Girar imagens
confirm-image-reencode-message = { $count ->
    [one] {$count} imagem JPEG não pode ser girada sem perdas por causa das dimensões
   *[other] {$count} imagens JPEG não podem ser giradas sem perdas por causa das dimensões
}.{"\u000A"}Recodificar e girar? A qualidade cai um pouco e isso não pode ser desfeito.
toast-text-convert-nothing = Nenhum arquivo precisa de conversão
toast-text-convert-backup-kept = Falha ao gravar; mantido {$name}{ $others ->
    [0] {""}
   *[other] { " " }e mais {$others}
}
similar-sort-title = Classificar em pastas de nome semelhante
similar-sort-target-label = Candidatas:
similar-sort-target-current = Subpastas desta pasta ({$count}): {$place}
similar-sort-target-opposite = Subpastas no outro painel ({$count}): {$place}
similar-sort-op-label = Operação:
similar-sort-op-move = Mover
similar-sort-op-copy = Copiar
similar-sort-col-name = Nome
similar-sort-col-dest = Destino
similar-sort-col-score = Grau
similar-sort-no-candidate = (sem correspondência)
similar-sort-summary = Classificar { $count ->
    [one] {$count} item
   *[other] {$count} itens
} em pastas: {$folders} (sem correspondência: {$none})
similar-sort-run = Executar
toast-similar-sort-tree = Primeiro, selecione itens na lista de arquivos
toast-similar-sort-unsupported = Não é possível classificar neste local
toast-similar-sort-no-folders = Não há pastas para onde classificar
toast-similar-sort-no-candidates = Nenhuma pasta de nome semelhante foi encontrada
progress-operation-find-duplicates = Localizando arquivos duplicados...
duplicate-scan-progress = { $count ->
    [one] {$count} arquivo examinado
   *[other] {$count} arquivos examinados
}...
toast-duplicates-none = Nenhum arquivo duplicado foi encontrado
toast-transfer-nothing-matched = Nenhum arquivo correspondeu à condição
toast-filtered-delete-none = Nenhum arquivo correspondeu ao filtro salvo{ $skipped ->
    [0] {""}
   *[other] { " " }(pastas ou links ilegíveis não verificados: { $skipped })
}
duplicate-title = Arquivos duplicados
duplicate-root = Pesquisado: {$path}
duplicate-root-reference = Cópias de { $count ->
    [one] {$count} arquivo de referência
   *[other] {$count} arquivos de referência
} pesquisadas em: {$path}
duplicate-reference-marker = (referência){" "}
duplicate-col-group = Grupo
duplicate-col-name = Nome
duplicate-col-location = Local
duplicate-col-size = Tamanho
duplicate-summary = { $groups ->
    [one] {$groups} grupo
   *[other] {$groups} grupos
} / arquivos duplicados: {$files} (manter um por grupo libera {$size})
duplicate-summary-reference = { $groups ->
    [one] {$groups} grupo
   *[other] {$groups} grupos
} / arquivos correspondentes: {$files} (excluir as cópias e manter os arquivos de referência libera {$size})
duplicate-summary-unreadable-files = {" "}/ arquivos ilegíveis: {$count}
duplicate-summary-unreadable-dirs = {" "}/ pastas ilegíveis, não pesquisadas: {$count}
duplicate-summary-skipped-links = {" "}(links deixados de fora: {$count})
duplicate-selection-none = Selecione os arquivos a excluir
duplicate-selection = { $count ->
    [one] {$count} selecionado
   *[other] {$count} selecionados
} ({$size})
duplicate-select-extras = Selecionar todos menos o primeiro de cada grupo(&F)
duplicate-select-non-reference = Selecionar todos menos os arquivos de referência(&R)
duplicate-clear-selection = Limpar seleção(&N)
duplicate-delete = Excluir(&D)
duplicate-options-title = Localizar arquivos duplicados
duplicate-options-roots = Pesquisar em: {$places}
duplicate-options-reference = Referência: {$names} ({$count})
duplicate-options-search-in = Pesquisar em: {$path}
duplicate-options-mode-all = Localizar todas as duplicatas(&A)
duplicate-options-mode-reference = Localizar cópias dos arquivos selecionados(&S)
duplicate-options-filter-label = Filtro(&F):
duplicate-options-filter-hint = ex.: *.jpg;*.png size:>1MB after:2024-01-01 - deixe em branco para incluir todos os arquivos
duplicate-options-error-dropped-tokens = Estas condições não podem ser usadas para restringir uma pesquisa de duplicatas: {$tokens}. (Não estão disponíveis condições que precisam ler o conteúdo dos arquivos ou percorrer subpastas, condições que se referem a etiquetas e condições que definem o escopo da pesquisa (in: / exclude:).)
duplicate-options-error-unreadable-tokens = Uma condição tem um valor que não pode ser lido: {$tokens}. Corrija-o para restringir a pesquisa de duplicatas (por exemplo size:<10MB / after:2026-01-01 / type:image)
toast-update-available = Atualização disponível: {$version} (clique para abrir)
toast-config-load-failed = Não foi possível ler a configuração; usando os padrões (clique para abrir)
jump-list-pinned = Fixados
jump-list-recent = Recentes
tray-menu-open = Abrir
tray-menu-new-window = Nova janela
tray-menu-exit = Sair
toast-hotkey-register-failed = Não é possível registrar a tecla de atalho {$chord} (em uso por outro aplicativo)
toast-hotkey-invalid = A tecla de atalho "{$value}" nas configurações não pode ser usada
toast-tray-icon-failed = Não foi possível mostrar o ícone na área de notificação (minimizar para a área de notificação continua desativado)
acc-name-file-list = Lista de arquivos
acc-name-folder-tree = Árvore de pastas
acc-name-command-bar = Barra de comandos
acc-name-drive-bar = Unidades
acc-name-folder-bar = Favoritos
acc-name-tab-bar = Guias
acc-name-tab-scroll-left = Rolar guias para a esquerda
acc-name-tab-scroll-right = Rolar guias para a direita
acc-name-info-tag-add = Adicionar etiqueta
acc-name-info-tag-remove = Remover etiqueta {$name}
acc-name-breadcrumb = Caminho
acc-name-address-bar = Endereço
acc-name-preview-pane = Visualização
acc-name-info-pane = Painel de detalhes
acc-name-column-header = Cabeçalhos de coluna
acc-name-menu = Menu
acc-action-open = Abrir
acc-action-press = Pressionar
acc-action-switch = Alternar
acc-action-navigate = Ir para
acc-action-expand = Expandir
acc-action-collapse = Recolher
acc-name-breadcrumb-chevron = Subpastas de {$name}
acc-detail-separator = {","}{" "}
s3-connect-dialog-title = Conectar ao armazenamento S3
s3-connect-dialog-endpoint = Ponto de extremidade:
s3-connect-dialog-port = Porta:
s3-connect-dialog-region = Região:
s3-connect-dialog-path = Bucket / caminho:
s3-connect-dialog-access-key = ID da chave de acesso:
s3-connect-dialog-secret-key = Chave de acesso secreta:
s3-connect-dialog-use-tls = Usar HTTPS (recomendado)
s3-connect-dialog-plain-warning = ⚠ HTTP simples não é criptografado
s3-connect-dialog-save-credentials = Salvar credenciais
s3-connect-dialog-connect = Conectar
s3-connect-dialog-error-empty-endpoint = Informe um ponto de extremidade (por exemplo s3.ap-northeast-1.amazonaws.com)
s3-connect-dialog-error-invalid-port = Informe um número de porta válido (1-65535)
s3-connect-dialog-error-empty-access-key = Informe um ID de chave de acesso
s3-connect-dialog-error-empty-secret-key = Informe uma chave de acesso secreta
menu-s3-connect = Conectar ao armazenamento S3(&3)...
s3-connect-error-title = Erro de conexão S3
s3-connect-error-failed = Falha ao conectar: { $message }
seafile-connect-dialog-title = Conectar ao Seafile
seafile-connect-dialog-server = Servidor:
seafile-connect-dialog-port = Porta:
seafile-connect-dialog-username = Usuário (e-mail):
seafile-connect-dialog-password = Senha:
seafile-connect-dialog-otp = Código 2FA (opcional):
seafile-connect-dialog-use-tls = Usar HTTPS (recomendado)
seafile-connect-dialog-plain-warning = ⚠ HTTP simples não é criptografado
seafile-connect-dialog-save-credentials = Salvar credenciais
seafile-connect-dialog-connect = Conectar
seafile-connect-dialog-error-empty-server = Informe um servidor (por exemplo seafile.example.com)
seafile-connect-dialog-error-invalid-port = Informe um número de porta válido (1-65535)
seafile-connect-dialog-error-empty-username = Informe um nome de usuário (endereço de e-mail)
seafile-connect-dialog-error-empty-password = Informe uma senha
menu-seafile-connect = Conectar ao Seafile(&E)...
seafile-connect-error-title = Erro de conexão do Seafile
seafile-connect-error-failed = Falha ao conectar: { $message }
seafile-connect-error-otp-required = Esta conta usa autenticação em duas etapas. Informe o código 2FA e conecte novamente.
mega-connect-dialog-title = Conectar ao MEGA
mega-connect-dialog-email = E-mail:
mega-connect-dialog-password = Senha:
mega-connect-dialog-otp = Código 2FA (opcional):
mega-connect-dialog-save-credentials = Permanecer conectado (salvar a sessão)
mega-connect-dialog-connect = Conectar
mega-connect-dialog-error-empty-email = Informe o endereço de e-mail da sua conta MEGA
mega-connect-dialog-error-empty-password = Informe uma senha
menu-mega-connect = Conectar ao MEGA(&K)...
mega-connect-error-title = Erro de conexão do MEGA
mega-connect-error-failed = Falha ao conectar: { $message }
mega-connect-error-otp-required = Esta conta usa autenticação em duas etapas. Informe o código 2FA e conecte novamente.
mega-connect-error-rejected = O endereço de e-mail, a senha ou o código de duas etapas está incorreto.
seafile-error-encrypted-library = Não é possível abrir a biblioteca criptografada "{ $name }" (o desbloqueio não é compatível)
transfer-report-title-copy = Itens não copiados
transfer-report-title-copy-verify = Itens com problemas de cópia ou verificação
transfer-report-title-move-verify = Itens com problemas de movimentação ou verificação
transfer-report-title-move = Itens não movidos
transfer-report-col-name = Nome
transfer-report-col-location = Local
transfer-report-col-reason = Motivo
transfer-report-reason-skipped = Ignorado
transfer-report-reason-failed = Falhou
transfer-report-reason-unknown = Desconhecido
transfer-report-reason-not-attempted = Não tentado
transfer-report-reason-verify-mismatch = Verificação divergente
transfer-report-reason-verify-unreadable = Não foi possível verificar
transfer-report-reason-not-verified = Não verificado (cópia no servidor)
transfer-report-reason-verify-mismatch-move = Verificação divergente (origem mantida)
transfer-report-reason-verify-unreadable-move = Não foi possível verificar (origem mantida)
transfer-report-reason-not-verified-move = Não verificado (origem mantida)
transfer-report-summary = { $count ->
    [one] { $count } item não foi transferido. Marque os que deseja tentar novamente.
   *[other] { $count } itens não foram transferidos. Marque os que deseja tentar novamente.
}
transfer-report-summary-verify = { $count ->
    [one] { $count } item teve problemas. Marque os que deseja tentar novamente.
   *[other] { $count } itens tiveram problemas. Marque os que deseja tentar novamente.
}
transfer-report-summary-verify-move = { $count ->
    [one] { $count } item teve problemas. A origem foi mantida (um problema em um arquivo dentro de uma pasta mantém a pasta inteira). Marque os que deseja tentar novamente.
   *[other] { $count } itens tiveram problemas. As origens foram mantidas (um problema em um arquivo dentro de uma pasta mantém a pasta inteira). Marque os que deseja tentar novamente.
}
transfer-report-retry = Tentar novamente(&R)
transfer-report-detail-not-queued = Não foi possível iniciar a transferência
transfer-report-detail-same-name = Outro item da mesma transferência tem o mesmo nome
transfer-report-detail-other-kind = Há no destino um item de outro tipo (arquivo ou pasta) com este nome
transfer-report-detail-too-large = O arquivo é grande demais para o sistema de arquivos do destino
transfer-report-detail-in-use = {$reason} (aberto em: {$apps})
op-export-list-title = Exportar lista de arquivos
progress-operation-export-list = Exportar lista de arquivos
op-copy-dir-tree-title = Copiar estrutura de pastas
progress-operation-copy-dir-tree = Copiar estrutura de pastas
export-list-progress-collecting = Coletando... ({$count})
export-list-col-name = Nome
export-list-col-path = Caminho
export-list-col-extension = Extensão
export-list-col-size = Tamanho
export-list-col-modified = Modificado
export-list-col-created = Criado
export-list-col-attributes = Atributos
export-list-title = Exportar lista de arquivos
export-list-target-checked = { $count ->
    [one] Destino: { $count } item marcado
   *[other] Destino: { $count } itens marcados
}
export-list-target-all = { $count ->
    [one] Destino: { $count } item na lista
   *[other] Destino: { $count } itens na lista
}
export-list-format-label = Formato:
export-list-bom = Adicionar BOM UTF-8 (para abrir no Excel)
export-list-columns-label = Colunas:
export-list-recursive = Incluir o conteúdo das subpastas
export-list-recursive-unavailable = Não é possível entrar em alguns itens desta lista
export-list-recursive-search = Os resultados da pesquisa não podem incluir o conteúdo das subpastas (as correspondências seriam duplicadas)
export-list-save-title = Salvar lista de arquivos como
export-list-filter-csv = Arquivos CSV
export-list-filter-tsv = Arquivos TSV
file-type-summary-title = Resumo por tipo de arquivo
file-type-summary-col-kind = Tipo
file-type-summary-col-group = Grupo
file-type-summary-col-count = Quantidade
file-type-summary-col-size = Tamanho
file-type-summary-col-share = Proporção
file-type-summary-kind-folder = Pastas
file-type-summary-kind-no-extension = Sem extensão
file-type-summary-selection-only = Somente itens selecionados(&S)
file-type-summary-total = Itens: { $count } / Tamanho total: { $size }
file-type-summary-total-with-folders = Itens: { $count } / Tamanho total: { $size } (pastas: { $folders }; o conteúdo delas não é contado à parte)
file-type-group-executable = Executável
file-type-group-image = Imagem
file-type-group-audio = Áudio
file-type-group-video = Vídeo
file-type-group-document = Documento
file-type-group-archive = Arquivo compactado
file-type-group-folder = Pasta
notification-history-title = Histórico de notificações
notification-history-col-time = Hora
notification-history-col-kind = Tipo
notification-history-col-message = Mensagem
notification-history-summary = { $count ->
    [one] Exibindo a notificação mais recente ({ $count }), da mais nova para a mais antiga.
   *[other] Exibindo as { $count } notificações mais recentes, da mais nova para a mais antiga.
}
notification-history-empty = Nenhuma notificação foi exibida ainda.
operation-log-title = Log de operações
operation-log-search-label = Buscar(&S):
operation-log-col-time = Hora
operation-log-col-operation = Operação
operation-log-col-origin = Origem
operation-log-col-outcome = Resultado
operation-log-col-target = Destino
operation-log-origin-forward = Normal
operation-log-origin-undo = Desfazer
operation-log-origin-redo = Refazer
operation-log-target-many = { $first } e mais { $count }
operation-log-detail-destination = Destino: { $path }
operation-log-detail-items = Itens ({ $count }):
operation-log-detail-truncated = { $count ->
    [one] { $count } item a mais não foi registrado (apenas os primeiros { $limit } itens de cada operação são mantidos).
   *[other] { $count } itens a mais não foram registrados (apenas os primeiros { $limit } itens de cada operação são mantidos).
}
operation-log-summary = { $count ->
    [one] Exibindo { $count } operação, da mais nova para a mais antiga.
   *[other] Exibindo { $count } operações, da mais nova para a mais antiga.
}
operation-log-summary-filtered = { $total ->
    [one] { $shown } de { $total } operação corresponde.
   *[other] { $shown } de { $total } operações correspondem.
}
operation-log-empty = Nenhuma operação foi registrada ainda.
operation-log-no-match = Nenhuma operação corresponde.
operation-log-export = Exportar(&E)...
operation-log-export-title = Exportar log de operações
operation-log-export-filter = Arquivos de texto
operation-log-export-done = { $count ->
    [one] { $count } operação exportada para { $path }.
   *[other] { $count } operações exportadas para { $path }.
}
operation-log-export-failed = Não foi possível exportar: { $error }
undo-history-title = Histórico de desfazer
undo-history-col-time = Hora
undo-history-col-operation = Operação
undo-history-col-target = Destino
undo-history-col-location = Local
undo-history-col-status = Status
undo-history-status-ready = Pode desfazer
undo-history-status-not-reversible = Não é possível desfazer
undo-history-status-blocked = Sobrepõe uma operação mais recente
undo-history-more = { $first } ({ $count } no total)
undo-history-empty = Nenhuma operação para desfazer
undo-history-summary-none = Selecione as operações a desfazer (seleção múltipla permitida)
undo-history-summary-ready = { $count ->
    [one] Desfazer a operação selecionada ({ $count }), da mais nova para a mais antiga
   *[other] Desfazer as { $count } operações selecionadas, da mais nova para a mais antiga
}
undo-history-summary-not-reversible = Não é possível desfazer "{ $operation }"
undo-history-summary-blocked = Para desfazer "{ $operation }", selecione também a operação mais recente "{ $by }", que alterou os mesmos itens
undo-history-summary-blocked-irreversible = Não é possível desfazer "{ $operation }" porque a operação mais recente "{ $by }" não pode ser desfeita
undo-history-button-undo = Desfazer
virtual-trash-title = Lixeira virtual
virtual-trash-col-time = Excluído
virtual-trash-col-name = Nome
virtual-trash-col-location = Local original
virtual-trash-col-status = Status
virtual-trash-status-ready = Restaurável
virtual-trash-status-partial = Parcialmente excluído
virtual-trash-status-unresolvable = Local desconhecido
virtual-trash-status-unreadable = Registro ilegível
virtual-trash-empty = A lixeira virtual está vazia
virtual-trash-summary-none = Selecione itens (seleção múltipla permitida)
virtual-trash-summary-ready = { $count ->
    [one] Restaurar o { $count } item selecionado para o local original
   *[other] Restaurar os { $count } itens selecionados para o local original
}
virtual-trash-summary-partial = { $count ->
    [one] Restaurar o { $count } item selecionado.
   *[other] Restaurar os { $count } itens selecionados.
} As pastas parcialmente excluídas são mescladas na pasta que ficou no local original, e a cópia da lixeira é mantida
virtual-trash-summary-unrestorable = Não é possível restaurar { $count } dos itens selecionados porque o local original é desconhecido (ainda é possível excluí-los permanentemente)
virtual-trash-button-restore = Restaurar
virtual-trash-button-discard = Excluir
virtual-trash-button-empty = Esvaziar tudo
virtual-trash-button-open-folder = Abrir pasta
virtual-trash-error-restore-title = Não foi possível restaurar da lixeira virtual: { $names }
notification-kind-info = Informação
notification-kind-success = Sucesso
notification-kind-warning = Aviso
notification-kind-error = Erro
finish-action-label = Ao concluir:
finish-action-none = Não fazer nada
finish-action-sleep = Suspender
finish-action-hibernate = Hibernar
finish-action-shutdown = Desligar
finish-action-countdown-title = Todas as tarefas concluídas
finish-action-countdown =
    Todas as tarefas foram concluídas. "{ $action }" será executado em { $seconds } s.
    Clique em Cancelar para continuar usando o computador.
finish-action-countdown-paused =
    Pausado enquanto uma janela aguarda sua resposta.
    "{ $action }" será executado { $seconds } s após o fechamento dela.
finish-action-execute-now = Executar agora
finish-action-failed = Não foi possível executar "{ $action }": { $detail }
finish-action-orphaned = Uma janela foi fechada enquanto suas tarefas ainda estavam em execução, então a ação ao concluir foi cancelada (o NextFiler não consegue mais saber quando essas tarefas terminam).
finish-action-unavailable = Não é possível definir a ação ao concluir porque uma janela foi fechada enquanto suas tarefas ainda estavam em execução. Reinicie o NextFiler para usá-la novamente.
finish-action-cancelled-window-closed = A janela que exibia a contagem regressiva foi fechada, então "{ $action }" foi cancelado.
job-list-title = Lista de tarefas
job-list-col-operation = Operação
job-list-col-target = Destino
job-list-col-submitted = Enviado
job-list-col-status = Status
job-list-status-queued = Na fila
job-list-status-running = Em execução
job-list-status-cancelling = Cancelando
job-list-summary = { $count ->
    [one] { $count } tarefa em execução ou em espera.
   *[other] { $count } tarefas em execução ou em espera.
}
job-list-empty = Nenhuma tarefa em execução ou em espera.
job-list-cancel-selected = Cancelar tarefa
job-list-col-finished = Concluído
job-list-col-outcome = Resultado
job-list-completed-header = Tarefas concluídas (últimas { $count })
job-list-completed-empty = Nenhuma tarefa foi concluída nesta sessão ainda.
job-list-outcome-succeeded = Concluída com sucesso
job-list-outcome-incomplete = Incompleta
job-list-outcome-failed = Falhou
job-list-outcome-cancelled = Cancelada
job-list-detail-unfinished = Itens não transferidos ({ $count }):
job-list-detail-unfinished-verify = Itens com problemas de cópia ou verificação ({ $count }):
job-list-detail-unfinished-verify-move = Itens com problemas de movimentação ou verificação ({ $count }):
job-list-detail-more = … e mais { $count }
