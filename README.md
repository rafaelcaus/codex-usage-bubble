# WIDGET CLAUDE CODEX para Windows

Acompanhe as cotas e os tokens do **Codex** e do **Claude** em um único widget flutuante.

**[Baixar para Windows](https://github.com/rafaelcaus/codex-usage-bubble/releases/latest/download/Codex-Claude-Widget-Windows.zip)** · [Ver versões](https://github.com/rafaelcaus/codex-usage-bubble/releases)

## Veja o widget

| Anéis | Barras |
| :---: | :---: |
| <img src="docs/images/aneis.png" alt="Codex e Claude lado a lado no formato Anéis, com percentuais de cota restante e tokens do dia" width="315"> | <img src="docs/images/barras.png" alt="Codex e Claude em linhas empilhadas com barras de cota, renovação e tokens do dia" width="360"> |

**Faixa**

<img src="docs/images/faixa.png" alt="Widget no formato Faixa com Codex e Claude em uma linha horizontal" width="680">

## Configurações e detalhamento

| Configurações | Resumo do consumo |
| :---: | :---: |
| <img src="docs/images/configuracoes.png" alt="Tela Geral com Anéis, Barras, Faixa e sincronização via Tailscale" width="385"> | <img src="docs/images/consumo-summary.png" alt="Resumo com cota semanal, tokens do PC sem cache e totais brutos da conta" width="340"> |

**Detalhamento de hoje no PC**

<img src="docs/images/consumo-day.png" alt="Detalhamento de entrada sem cache, leitura de cache, saída e total bruto" width="420">

As capturas usam dados de demonstração.

## Instalação fácil

1. [Baixe o ZIP oficial](https://github.com/rafaelcaus/codex-usage-bubble/releases/latest/download/Codex-Claude-Widget-Windows.zip).
2. Extraia a pasta inteira e abra **Instalar Widget.cmd**.
3. O instalador verifica SHA-256, instala somente no perfil do usuário e cria um atalho na área de trabalho. Não precisa de administrador nem de login no GitHub.
4. Entre nos aplicativos oficiais. Para o Claude, abra o modo Code no Desktop ou use o Claude Code autenticado.

Codex e Claude ficam habilitados. Se uma conta não estiver conectada, seus dados podem aparecer indisponíveis; isso não impede o outro serviço de funcionar.

## Formato do widget

Em **Configurações → Geral**, ative **Mostrar Codex** e **Mostrar Claude** para reunir os dois na mesma janela. Ao selecionar um formato, o widget muda na hora. Clique em **Salvar** para manter a escolha ou em **Cancelar** para voltar. O botão **↻** no canto superior esquerdo alterna entre Anéis, Barras e Faixa e continua no mesmo ponto da tela.

- **Anéis** coloca as cotas lado a lado. Com ambos ativos, clique no anel do serviço para abrir seus detalhes. **Recolher** e **Expandir** controlam o conjunto.
- **Barras** empilha os dois serviços e mostra os limites disponíveis.
- **Faixa** usa uma linha horizontal com o essencial de cada serviço.

Nos três formatos, a cota mostra a porcentagem restante. O valor em turquesa indica os tokens usados hoje. Quando há sincronização, o cartão indica a soma dos PCs ou sinaliza uma leitura parcial. Arraste de qualquer lado para mover o conjunto. Clique no serviço desejado para abrir seus detalhes. O modo compacto funciona nos três formatos. Com um único serviço em Anéis, clicar no anel alterna o modo compacto e clicar no texto abre os detalhes.

## Escolher o que aparece

Botão direito na bolha → **Abrir configurações → Informações**:
- Quando renova.
- Segundo limite, quando fornecido pelo serviço.
- Tokens de hoje sem leitura de cache.
- Média bruta de 7 dias da conta do Codex, no painel de detalhes.
- Resets disponíveis do Codex.

Em **Geral**, ative **Só no Codex e Claude** para manter o widget visível sobre os dois aplicativos de desktop. Desative a opção para deixá-lo visível sobre outros aplicativos também.

As opções ficam salvas. O cartão se ajusta ao conteúdo. O modo compacto mantém o nome e o anel.

**Codex** mostra no cartão a entrada sem cache mais a saída desde a meia-noite local. O resumo mostra separadamente o último dia bruto informado pela conta, com a data do serviço, e o total acumulado em todos os dispositivos. Esses números vêm de `account/usage/read` e podem chegar com atraso. Enquanto o dia atual estiver pendente, o resumo mostra “Aguardando atualização”. A soma local pode ter outra data de corte e já estar incluída na conta.

**Claude Pro** mostra os limites compartilhados da conta e os tokens de entrada, gravação de cache e saída deste PC, excluindo a leitura de cache. O indicador do plano informa percentuais e prazos. A contagem de tokens vem dos registros locais do Claude Code.

**Configurações → Geral → Sincronizar PCs · Tailscale** conecta a um receptor configurado previamente na mesma conta Tailscale. A versão instalada aparece no topo da janela e o estado da conexão fica abaixo do botão. A conexão é aplicada imediatamente. No segundo PC, selecione o nome do receptor e confirme. A cada 15 segundos o widget troca apenas os contadores diários dos dois serviços, horários e hashes dos IDs. As duas máquinas devem usar as mesmas contas de consumo e o mesmo fuso. O resumo mostra a idade da amostra mais antiga. Uma amostra retida por 3 minutos ou mais fica marcada como parcial. Só entram registros locais disponíveis no dia. Reiniciar sem o outro PC conectado perde a amostra remota até reconectar.

Para preparar o receptor, use o ID estável do cliente em Peer do comando tailscale status --json. Salve {"peer_id":"ID_DO_CLIENTE","server":true} em %LOCALAPPDATA%\ClaudeCodeUsageBubble\pc-sync.json e reinicie o widget. Com a porta 47629 livre e o computador local confiável, use `tailscale serve --bg --tcp=47629 --proxy-protocol=1 tcp://127.0.0.1:47629`. O receptor confia no cabeçalho PROXY v1 do encaminhador local e verifica o IPv4 Tailscale do dispositivo pareado. Não use Funnel. Para desativar o encaminhamento use `tailscale serve --tcp=47629 off` além de desligar a sincronização no menu. Não exponha essa porta local em redes públicas.

**Sincronizar PCs → Pasta privada** é uma alternativa opcional. Selecione em cada PC a mesma pasta privada já sincronizada, com as mesmas contas e fuso. O widget cria arquivos diários em WidgetClaudeCodex-v1, separados por serviço e computador. Eles contêm contagens, horários e identificadores resumidos por hash, legíveis por quem tiver acesso à pasta. Nenhuma conversa ou chave é copiada. A coleta inclui os dois serviços mesmo se o cartão estiver oculto. O menu permite desligar sem apagar o histórico.

A sincronização consulta a pasta a cada 30 segundos. O cartão soma os registros disponíveis de hoje sem leitura do cache e usa a maior cópia por ID de sessão do Codex ou solicitação do Claude. O resumo mostra o número de PCs e a idade da amostra mais antiga em minutos. Computadores ausentes, IDs diferentes para a mesma atividade, troca de conta e registros incompletos podem alterar a soma. Ela não é somada ao bruto oficial. Os ciclos permanecem locais.

**Ver detalhes do consumo** abre em **Resumo**. Consulte **Hoje no PC** ou **Ciclos no PC** para ver o detalhamento local. Expanda **Por modelo** para consultar as entradas, as saídas e o cache de cada modelo.

Cada equivalente corresponde ao peso de um token de entrada padrão do GPT-6.3 Astra no Codex ou do Opus 5.5 no Claude. A estimativa soma os volumes multiplicados pelas tarifas de cada modelo e divide pela tarifa de entrada da referência do serviço. As bases vêm das [taxas de créditos do Codex](https://learn.chatgpt.com/docs/pricing) e dos [preços da API da Anthropic](https://platform.claude.com/docs/en/about-claude/pricing) consultados em 13/12/2026. A assinatura pode aplicar regras próprias. Os equivalentes servem para comparar períodos dentro do mesmo serviço.

O widget assume velocidade padrão quando ausente e gravação de 5 minutos em registros antigos do Claude sem duração. Se faltar um peso, a leitura local volta ao total sem leitura de cache e o painel indica a lacuna. A relação observada de equivalentes locais por ponto percentual aparece após uma variação de pelo menos 3 pontos na mesma janela. Uso em outros dispositivos e atrasos das leituras podem afetar essa relação.

Em **Ver detalhes do consumo**, o widget também mostra os tokens locais sem leitura de cache no ciclo de cada cota, o início estimado pela duração da janela e o tempo decorrido. Quando o uso cai pelo menos um ponto percentual mantendo o mesmo prazo, a contagem parcial começa na primeira leitura da queda. Sessões remotas sem registros neste PC ficam fora desses totais.

No Codex, cada arquivo mantém a identidade inicial da sessão mesmo quando um subagente herda cabeçalhos do pai. O contador soma variações do acumulado e ignora repetições. Quando disponível, o total bruto da conta aparece com a data do serviço, separado do dia local. A projeção usa até 15 minutos da mesma janela semanal e recomeça após a renovação.

No Claude, partes da mesma resposta são consolidadas por identificação da requisição ou mensagem. Se a resposta atravessar um reset, a nova janela recebe o aumento da saída. Para Haiku 5.5, a faixa de preço depende da entrada de cada requisição, incluindo cache. O patamar mais alto começa acima de 100 mil tokens.

## Atualizações automáticas

O atalho **Atualizar aplicativo** fica diretamente no menu do botão direito e procura/instala uma versão mais nova. A versão instalada aparece no submenu de atualizações.

Ativas a cada hora pelo instalador. O aplicativo procura somente releases deste fork e valida o SHA-256 informado pelo GitHub antes de substituir o executável. Configurações e histórico são preservados. Botão direito permite conferir atualizações ou mudar a frequência.

## Dados e segurança

Leia [SECURITY.md](SECURITY.md). O aplicativo usa credenciais já existentes dos CLIs no próprio computador. Não distribui contas do autor, tokens GitHub ou senhas. Configurações e histórico ficam em `%APPDATA%\ClaudeCodeUsageBubble`; o executável fica em `%LOCALAPPDATA%\ClaudeCodeUsageBubble`.

Histórico Codex com 35 dias de retenção: veja [HISTORY.txt](HISTORY.txt). Registra percentual, tokens e mudanças de ciclo enquanto o aplicativo está aberto. Não é uma franquia fixa em tokens.

## Desenvolvimento

Rust/Win32, Windows x64 e ferramentas MSVC/Windows SDK.

```powershell
cargo test --release --locked
cargo build --release --locked
.\package.ps1
```

O pacote sai em `dist/Codex-Claude-Widget-Windows.zip`. O empacotador usa uma lista fechada de arquivos; não inclui dados do perfil, credenciais, `.git`, backups ou logs.

Fork: [rafaelcaus/codex-usage-bubble](https://github.com/rafaelcaus/codex-usage-bubble).
Derivado de [tiennm99/claude-code-usage-bubble](https://github.com/tiennm99/claude-code-usage-bubble), licença Apache-2.0. O nome interno do executável continua `claude-code-usage-bubble.exe` por compatibilidade.

## Assinatura, API e gateway são fontes diferentes

Em **Abrir configurações → Contas**, Codex e Claude têm seletores próprios. **Oficial** consulta os limites da conta do serviço. **API** exibe os campos técnicos desse serviço. Preferências antigas em modo automático abrem como **Oficial** e conservam os dados de API já preenchidos.

Para API externa, informe uma URL HTTPS **GET de consumo**, autenticação e os caminhos JSON de consumo usado e limite total do mesmo período (por exemplo `/quota/used` e `/quota/limit`). A URL de geração de respostas normalmente não serve. Data de renovação e período são opcionais; o widget não inventa esses valores. A chave é guardada no Gerenciador de Credenciais do usuário Windows, vinculada ao serviço e à URL exata. Tokens da assinatura nunca são reutilizados no gateway; redirecionamentos da consulta externa são bloqueados.

A Clipoos documenta a consulta `https://clipoos.online/usage`. O formato da resposta autenticada ainda precisa ser confirmado para fornecer preenchimento automático; a integração genérica permite campos explícitos. Não use POST nesse endereço para monitorar consumo. Nenhuma chave deve ser enviada por chat.

A janela reúne **Geral**, **Informações** e **Contas**. Use **Salvar** para aplicar as escolhas ou **Cancelar** para descartar a edição. O menu curto mantém atualizar dados, detalhes, modo compacto e atualizar aplicativo. Recursos antigos continuam em Mais opções.

Em **Oficial**, o widget lê os indicadores disponíveis no Claude Desktop pelo Windows. No modo Code, abra **Uso** para atualizar a janela que estiver oculta. Quando o Desktop deixa de mostrar a cota, o widget tenta consultar a sessão local do Claude Code, se disponível. Sem uma consulta mais recente, mantém a última leitura do Desktop até o reset conhecido e marca a cota com um asterisco após 90 segundos. Com o Desktop minimizado, os indicadores podem ficar inacessíveis.
Na v0.6.20, instalações anteriores recebem uma migração única que ativa a checagem automática a cada hora, inclusive se antes estava diária ou desativada. Depois disso o usuário pode escolher outra frequência nas configurações. A versão antiga precisa primeiro receber essa atualização; se estava no modo manual, use Atualizar aplicativo uma vez. O widget precisa estar aberto e conectado à internet.
