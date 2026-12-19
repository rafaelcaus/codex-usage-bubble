<div align="center">

<img src="docs/images/capa.svg" width="100%" alt="Widget Claude Codex para Windows — Duas IAs. Um só olhar.">

**Quanto ainda dá para usar?** Veja a cota restante do Codex e do Claude, a hora da renovação e os tokens de hoje enquanto você programa.

<a href="https://github.com/rafaelcaus/codex-usage-bubble/releases/latest/download/Codex-Claude-Widget-Windows.zip"><img src="https://img.shields.io/badge/↓%20%20BAIXAR%20PARA%20WINDOWS-5EEADF?style=for-the-badge&amp;labelColor=14172B" alt="Baixar para Windows"></a>

[Como instalar](#instalação-fácil)　 ·　 [Como funciona a medição](#como-interpretar-a-medição)　 ·　 [Versões](https://github.com/rafaelcaus/codex-usage-bubble/releases)

<img src="docs/images/faixa.png" width="790" alt="Faixa horizontal com saldo, renovação e tokens sem leitura de cache do Codex e do Claude">

**FAIXA**　·　*Os dois serviços em uma linha.*

</div>

## Três formatos para o seu espaço

Clique no botão do canto superior esquerdo para alternar entre **Faixa**, **Anéis** e **Barras**. O botão fica no mesmo lugar para você comparar os formatos sem mover o mouse.

| Anéis · destaque para a cota | Barras · leitura vertical |
| :---: | :---: |
| <img src="docs/images/aneis.png" alt="Anéis de cota do Codex e do Claude" width="305"> | <img src="docs/images/barras.png" alt="Barras de cota e renovação" width="355"> |

## Do saldo ao detalhe de cada token

Em **Configurações → Informações → Tokens de hoje**, escolha **Ponderado (estimativa)**, **Sem leitura de cache**, **Bruto com cache** ou **Custo de API (US$)**. O padrão ≈ ponderado expressa custo relativo ao preço de entrada de um modelo de referência. O saldo em % é informado pelo serviço. As imagens podem mostrar o modo sem leitura de cache.

| Resumo | Composição |
| :---: | :---: |
| <img src="docs/images/consumo-summary.png" alt="Resumo com os dois totais e a cobertura" width="396"> | <img src="docs/images/consumo-day.png" alt="Entrada, cache, saída e raciocínio" width="396"> |

<details>
<summary><strong>Veja o painel de configurações</strong></summary>

<p align="center"><img src="docs/images/configuracoes.png" alt="Configurações de formato, tamanho e sincronização" width="480"></p>
<p align="center"><img src="docs/images/contas.png" alt="Entrar no Codex e no Claude pela aba Contas" width="480"></p>

</details>

*As imagens usam dados de demonstração. A porcentagem da assinatura vem do serviço e é independente da contagem de tokens.*

## Instalação fácil

1. [Baixe o ZIP oficial](https://github.com/rafaelcaus/codex-usage-bubble/releases/latest/download/Codex-Claude-Widget-Windows.zip).
2. Extraia a pasta inteira e abra **Instalar Widget.cmd**.
3. O instalador verifica SHA-256, instala somente no perfil do usuário e cria um atalho na área de trabalho. Não precisa de administrador nem de login no GitHub.
4. Em **Configurações → Contas**, selecione **Oficial** e clique em **Entrar no Claude** ou **Entrar no Codex**. Conclua a autorização no navegador aberto pelo cliente oficial. Se o Claude Code não for encontrado, o widget oferece instalar o pacote oficial pelo WinGet e iniciar o login após sua confirmação. Se o Codex estiver ausente, o botão abre o guia de instalação. Salve se tiver alterado a fonte.

O login vale para este PC. O Tailscale sincroniza contadores e não transfere credenciais. A sessão do Claude Desktop pode estar ativa mesmo quando falta a do Claude Code. O aviso de sessão local indica apenas que há uma credencial disponível. A confirmação da cota depende da consulta ao serviço.

Codex e Claude ficam habilitados. Se uma conta não estiver conectada, seus dados podem aparecer indisponíveis; isso não impede o outro serviço de funcionar.

## Formato do widget

Em **Configurações → Geral**, ative **Mostrar Codex** e **Mostrar Claude** para reunir os dois na mesma janela. Ao selecionar um formato, o widget muda na hora. Clique em **Salvar** para manter a escolha ou em **Cancelar** para voltar. O botão **↻** no canto superior esquerdo alterna entre Anéis, Barras e Faixa e continua no mesmo ponto da tela.

- **Anéis** mostra o saldo de cada limite. Quando há 5 horas e 7 dias, o anel externo acompanha as 5 horas e o interno acompanha a semana. Se houver apenas um limite, aparece um único anel. Com ambos ativos, clique no anel do serviço para abrir seus detalhes. A seta inferior recolhe ou expande o conjunto.
- **Barras** empilha os dois serviços e mostra os limites disponíveis.
- **Faixa** coloca os serviços lado a lado e mostra os dois limites quando disponíveis no modo expandido.

Nos três formatos, a cor acompanha o saldo restante. Turquesa indica mais de 50%, azul de 26% a 50%, âmbar de 11% a 25%, laranja até 10% e vermelho indica saldo esgotado. O tempo até a renovação aparece em texto, com segundos apenas no último minuto. O painel de detalhes segue as mesmas faixas de cor para os dois serviços. O valor diário segue a métrica selecionada. O resumo informa lacunas ou inconsistências. Confira a origem, a quantidade de PCs e a idade dos dados no resumo. Arraste de qualquer lado para mover o conjunto. Clique no serviço desejado para abrir seus detalhes. O modo compacto funciona nos três formatos. Com um único serviço em Anéis, clicar no anel alterna o modo compacto e clicar no texto abre os detalhes.

## Escolher o que aparece

Botão direito na bolha → **Abrir configurações → Informações**:
- Quando renova.
- Segundo limite, quando fornecido pelo serviço.
- Tokens de hoje na métrica selecionada.
- Média de 7 dias informada pela conta do Codex, no painel de detalhes.
- Resets disponíveis do Codex.

Em **Geral**, ative **Só no Codex e Claude** para manter o widget visível sobre os dois aplicativos de desktop. Desative a opção para deixá-lo visível sobre outros aplicativos também.

As opções ficam salvas. O cartão se ajusta ao conteúdo. O modo compacto mantém o nome e o anel.

## Como interpretar a medição

| Serviço | Total bruto nos detalhes | Sem leitura de cache |
|---|---|---|
| Codex | Entrada total + saída | Entrada total − leitura + saída |
| Claude Code | Entrada comum + criação + leitura + saída | Entrada comum + criação + saída |

No Codex, a escrita de cache já pertence à entrada. O raciocínio já pertence à saída. Campos opcionais desconhecidos aparecem como não informados. A porcentagem restante vem do serviço. O resumo também identifica os tokens informados pela conta do Codex via `account/usage/read`. Esse agregado pode ter outra abrangência, data e metodologia. Ele fica fora da soma dos registros.

O leitor usa o horário local do Windows. Atribui a resposta ao dia do primeiro encerramento válido. Cópias posteriores podem preencher detalhes ausentes. Valores incompatíveis sinalizam inconsistência. Observações provisórias aparecem com cobertura parcial. Os PCs trocam registros de hoje e ontem. Para reconhecer cópias mais antigas neste PC, o leitor consulta os identificadores de respostas concluídas nos históricos locais anteriores. Os arquivos diários em `%LOCALAPPDATA%\ClaudeCodeUsageBubble\measurements-v2` preservam os contadores locais, horários, modelo, origem, qualidade e identificadores transformados por hash. Não armazenam texto das conversas. O histórico fica no perfil do Windows, separado por serviço. A troca de conta no mesmo perfil pode misturar medições.

**Configurações → Geral → Sincronizar PCs · Tailscale** conecta a um receptor configurado previamente na mesma conta Tailscale. A versão instalada aparece no topo da janela e o estado da conexão fica abaixo do botão. A conexão é aplicada imediatamente. No segundo PC, selecione o nome do receptor e confirme. A cada 15 segundos o widget troca contadores, modelo e velocidade de uma lista fechada, qualidade, horários e identificadores pseudonimizados. As duas máquinas devem usar as mesmas contas de consumo e o mesmo fuso. O resumo mostra a idade da amostra mais antiga. Uma amostra retida por 3 minutos ou mais fica marcada como parcial. Atualize os dois PCs para o protocolo V3. Versões anteriores ficam fora da união. O cache local por par mantém amostras em oito datas para os ciclos. Dias anteriores são recuperados gradualmente. Lacunas e dados antigos são sinalizados.

Para preparar o receptor, use o ID estável do cliente em Peer do comando tailscale status --json. Salve {"peer_id":"ID_DO_CLIENTE","server":true} em %LOCALAPPDATA%\ClaudeCodeUsageBubble\pc-sync.json e reinicie o widget. Com a porta 47629 livre e o computador local confiável, use `tailscale serve --bg --tcp=47629 --proxy-protocol=1 tcp://127.0.0.1:47629`. O receptor confia no cabeçalho PROXY v1 do encaminhador local e verifica o IPv4 Tailscale do dispositivo pareado. Não use Funnel. Para desativar o encaminhamento use `tailscale serve --tcp=47629 off` além de desligar a sincronização no menu. Não exponha essa porta local em redes públicas.

**Sincronizar PCs → Pasta privada** é uma alternativa opcional. Selecione em cada PC a mesma pasta privada já sincronizada, com as mesmas contas e fuso. O widget cria arquivos diários em WidgetClaudeCodex-v3, separados por serviço e computador. Eles contêm contagens, modelo, velocidade, horários e identificadores resumidos por hash, legíveis por quem tiver acesso à pasta. Nenhuma conversa ou chave é copiada. A coleta inclui os dois serviços mesmo se o cartão estiver oculto. O menu permite desligar sem apagar o histórico.

A sincronização consulta a pasta a cada 30 segundos. IDs sem vínculo conhecido entre as cópias, registros ausentes e PCs desconectados podem afetar os totais. O cálculo por ciclo também usa a união dos PCs quando disponível.

**Ver detalhes do consumo** abre em **Resumo**. A aba **Composição** mostra entrada, leitura, escrita, saída e raciocínio quando disponíveis. Expanda **Por modelo neste PC** para consultar os registros locais. A aba **Ciclos no PC** depende dos arquivos originais disponíveis.

**Custo de API (US$)** estima o preço das respostas registradas, considerando modelo, velocidade informada, tamanho da entrada por chamada e duração de cache conforme as tarifas disponíveis. Esse valor não é a fatura nem o desconto da assinatura. O ponderado usa pesos padrão fixos e independe da velocidade. Em Composição, abra Por modelo para comparar as parcelas.

O aplicativo baixa uma tabela pública de preços [LiteLLM](https://github.com/BerriAI/litellm/blob/main/model_prices_and_context_window.json) por HTTPS uma vez ao dia, sem incluir IDs de conta, registros ou conversas na consulta. Os preços Standard compatíveis valem a partir da coleta local. O histórico conserva até 366 alterações. Casos especiais e modelos sem tarifa dinâmica válida usam as tabelas internas quando disponíveis. Datas de coleta distintas podem produzir diferenças entre PCs.

Em **Ciclos**, a calibração compara os pontos percentuais observados com respostas do mesmo período e escopo. A estimativa de 100% é uma extrapolação. A confiança descreve a cobertura de ciclos. Uma janela parcial ou desatualizada não serve de base para projetar a franquia. A v0.6.47 inicia uma nova série de calibração para não combinar pesos de versões diferentes. Os registros de tokens continuam disponíveis.

Cada equivalente corresponde ao peso de um token de entrada padrão do GPT-6.3 Astra no Codex ou do Opus 5.5 no Claude. A estimativa soma os volumes multiplicados pelas tarifas de cada modelo e divide pela tarifa de entrada da referência do serviço. As bases vêm das [tarifas Standard da OpenAI](https://developers.openai.com/api/docs/pricing) e dos [preços da API da Anthropic](https://platform.claude.com/docs/en/about-claude/pricing) consultados em 19/12/2026. A assinatura pode aplicar regras próprias. Os equivalentes servem para comparar períodos dentro do mesmo serviço.

O widget assume velocidade padrão quando ausente. No Claude, usa a duração da gravação de cache informada no registro ou nas iterações. Se a duração não puder ser determinada, conserva o volume e omite a estimativa que depende dela. Quando falta um peso ou tarifa, o detalhe indica a cobertura parcial. Sem nenhum valor conhecido, aparece “Indisponível”. A relação observada de equivalentes por ponto percentual aparece após uma variação de pelo menos 3 pontos na mesma janela. Uso em outros dispositivos e atrasos das leituras podem afetar essa relação.

Em **Ver detalhes do consumo**, o widget também mostra o consumo por ciclo, o escopo e a cobertura, o início estimado pela duração da janela e o tempo decorrido. Quando o uso cai pelo menos um ponto percentual mantendo o mesmo prazo, a contagem parcial começa na primeira leitura da queda. O histórico local de cotas mantém até 35 dias de observações por janela, com horário, percentual, estimativa e escopo. As revisões de segurança automáticas do Codex aparecem nos volumes técnicos e têm peso zero no ponderado. Os equivalentes não predizem o débito da assinatura. A [OpenAI explica a diferença entre créditos e uso incluído](https://help.openai.com/en/articles/20001275-agentic-tools-in-chatgpt).

No Codex, cada arquivo mantém a identidade inicial da sessão mesmo quando um subagente herda cabeçalhos do pai. O contador prioriza `token_usage_record.payload.usage` por `response_id`. Confere quais respostas um acumulado cobre e usa as diferenças em trechos antigos. Sem uma referência anterior, um saldo compatível com a última resposta pode entrar como parcial, sem criar vínculo permanente apenas pela proximidade de horário e pelo valor igual. Uma queda sem reinício comprovado deixa uma lacuna. A projeção usa até 15 minutos da mesma janela semanal e recomeça após a renovação.

No Claude, partes da mesma resposta são consolidadas por identificação da requisição ou mensagem. Quando uma resposta atravessa um reset, a conclusão determina a janela. Encerramentos por ferramenta também são válidos. Se houver iterações compatíveis, o leitor soma as iterações uma única vez. Para Haiku 5.5, a faixa de preço depende da entrada de cada requisição, incluindo cache. O patamar mais alto começa acima de 100 mil tokens.

## Atualizações automáticas

Em **Configurações → Geral**, clique em **Buscar atualização** para procurar uma versão mais nova. A versão instalada aparece no alto da janela.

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

A janela reúne **Geral**, **Informações** e **Contas**. Use **Salvar** para aplicar as escolhas ou **Cancelar** para descartar a edição. O clique direito abre uma lista única com **Ver consumo**, **Atualizar dados**, **Modo compacto**, **Mostrar sempre**, **Só no Claude ou Codex**, **Ocultar widget**, **Configurações**, **Atualizar aplicativo** e **Sair**. A janela de configurações procura espaço livre ao lado do widget. [Veja o menu e suas ações](docs/menu-pt-br.md).

Em **Oficial**, o widget consulta a cota pela sessão do Claude Code com a tela **Uso** fechada. Nos últimos quatro minutos de validade ou após o vencimento, tenta renovar pelo cliente oficial do Claude Code, em segundo plano e sem enviar mensagens ao modelo. É necessário ter feito o login inicial no Claude Code. Uma autorização revogada pode exigir novo login. Se a consulta falhar, confira a origem, a hora e o aviso nos detalhes. A leitura dos indicadores visíveis do Claude Desktop continua disponível como alternativa.
Na v0.6.20, instalações anteriores recebem uma migração única que ativa a checagem automática a cada hora, inclusive se antes estava diária ou desativada. Depois disso o usuário pode escolher outra frequência nas configurações. A versão antiga precisa primeiro receber essa atualização; se estava no modo manual, use Atualizar aplicativo uma vez. O widget precisa estar aberto e conectado à internet.
