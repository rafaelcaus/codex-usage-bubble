# WIDGET CLAUDE CODEX para Windows

Widget flutuante com duas bolhas identificadas: **CODEX** e **CLAUDE**.
Cada pessoa consulta suas próprias contas, autenticadas pelos CLIs oficiais.

## Instalação fácil

1. [Baixe o ZIP oficial](https://github.com/rafaelcaus/codex-usage-bubble/releases/latest/download/Codex-Claude-Widget-Windows.zip).
2. Extraia a pasta inteira e abra **Instalar Widget.cmd**.
3. O instalador verifica SHA-256, instala somente no perfil do usuário e cria um atalho na área de trabalho. Não precisa de administrador nem de login no GitHub.
4. Instale os CLIs oficiais dos serviços que pretende consultar e faça seu próprio login. O instalador não instala CLIs nem solicita senhas.

Codex e Claude ficam habilitados. Se uma conta não estiver conectada, seus dados podem aparecer indisponíveis; isso não impede o outro serviço de funcionar.

## Escolher o que aparece

Botão direito na bolha → **Abrir configurações → Informações**:
- Quando renova.
- Segundo limite, quando fornecido pelo serviço.
- Uso de hoje do Codex e do Claude Code neste PC, somando entrada processada e saída desde a meia-noite local.
- Média bruta de 7 dias da conta do Codex, no painel de detalhes.
- Resets disponíveis do Codex.

As opções ficam salvas. O cartão se ajusta ao conteúdo. O modo compacto mantém o nome e o anel.

Em **Ver detalhes do consumo**, Codex e Claude Code mostram a entrada sem cache, a entrada reutilizada do cache, a saída e o total bruto registrado no dia. O Claude Code mostra a gravação de cache à parte. Essa parcela entra no cartão porque corresponde a entrada processada. O percentual da cota da conta é exibido separadamente.

Em **Ver detalhes do consumo**, o widget também mostra os tokens locais sem leitura de cache no ciclo de cada cota, o início estimado pela duração da janela e o tempo decorrido. Sessões remotas sem registros neste PC ficam fora desses totais.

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

Em **Oficial**, o widget lê a cota da sessão aberta no Claude Desktop pelo Windows. No modo Code, a cota de 5 horas pode ser lida pelo indicador da conversa. Abra **Uso** para atualizar a amostra semanal. O horário da última leitura aparece nos detalhes. Em instalações sem o Desktop, a consulta também pode usar o login local do Claude Code. Falhas de autenticação do computador de outra pessoa exigem diagnóstico local; não são resolvidas copiando credenciais do autor.
Na v0.6.20, instalações anteriores recebem uma migração única que ativa a checagem automática a cada hora, inclusive se antes estava diária ou desativada. Depois disso o usuário pode escolher outra frequência nas configurações. A versão antiga precisa primeiro receber essa atualização; se estava no modo manual, use Atualizar aplicativo uma vez. O widget precisa estar aberto e conectado à internet.
