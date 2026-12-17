# Menu do widget

Clique com o botão direito no widget ou no ícone perto do relógio. Todas as ações ficam em uma lista única. No widget, o menu abre abaixo do cartão. Se faltar espaço, procura a parte superior ou uma lateral livre. Pelo ícone da bandeja, abre junto ao ponteiro.

![Menu do widget com Mostrar sempre selecionado](images/menu.png)

- **Ver consumo** abre o detalhamento do serviço selecionado.
- **Atualizar dados** consulta os saldos.
- **Modo compacto** alterna a apresentação. A marca indica que o modo está ativo.
- **Mostrar sempre** mantém o widget visível ao trocar de aplicativo, respeitando a proteção de tela cheia.
- **Só no Claude ou Codex** acompanha a janela ativa dos aplicativos de desktop.
- **Ocultar widget** mantém o aplicativo em execução. Para voltar, escolha um dos dois modos de exibição pelo ícone perto do relógio.
- **Atualizar aplicativo** procura e instala uma versão mais recente.
- **Configurações** reúne as abas Geral, Informações e Contas. Em Geral ficam a sincronização, o formato, o tamanho e a busca de atualizações do aplicativo.
- **Sair** encerra o aplicativo.

Testes do fluxo automático conferem instalação após detecção, bloqueio de ciclos simultâneos, ausência de instalação quando já atualizado ou quando a consulta falha e liberação para tentar novamente após falha na instalação. O instalador é simulado nesses testes; nenhuma instalação real do usuário é substituída.

No modo compacto ficam apenas o círculo e o botão Ver mais. O círculo e os botões Ver mais/Ver menos alternam a visualização; o arraste continua movendo o widget. O modo é salvo nas preferências, sem interromper consultas ou a atualização automática do programa.

A partir da v0.6.13, pressionar e soltar o botão esquerdo alterna imediatamente. O arraste só começa após movimento do ponteiro e nunca é tratado como clique, mesmo quando volta ao ponto inicial. Ver mais/Ver menos têm estilo de texto discreto, sem card destacado. O teste de regressão usa mensagens reais em uma janela Win32 oculta, sem mover o ponteiro real nem alterar preferências do usuário.
