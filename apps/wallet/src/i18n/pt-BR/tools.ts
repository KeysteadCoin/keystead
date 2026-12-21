// Draft translation (pt-BR), not yet checked by a native speaker.
import type { Messages } from "../en";
// Strings for screens/Node.tsx, Updates.tsx, Details.tsx, Connection.tsx, AddressBook.tsx, SendChoices.tsx, SignMessage.tsx, ScanQr.tsx, RawTransaction.tsx, Notices.tsx.
import { plural } from "../plural";

export const tools: Messages["tools"] = {
  node: {
    copyLogFailed: "Não foi possível copiar. Selecione o registro e copie manualmente.",
    keyTrusted: "{address}: a nova chave dele é confiável; ele volta a ser usado a partir da próxima sincronização.",
    keyChanged:
      "{address} mostra uma chave diferente de antes, então não é usado. Alguém pode estar entre você e ele. Se o operador dele disser que a chave mudou, compare-a com a que ele ler para você e depois confie nela.",
    keyShowsNow: "A chave que ele mostra agora:",
    keyShowsNowLabel: (address: string) => `Chave que ${address} mostra agora`,
    trustNewKey: "Confiar na nova chave",
    /** What the user types to approve a deep reorganisation. */
    approveWords: "seguir o outro ramo",
    approved: (height: number) =>
      `Aprovado. A carteira segue o outro ramo na próxima sincronização, se ele ainda chegar ao bloco ${height}.`,
    approveOtherBranch: "Aprovar o outro ramo",
    splitAlert: (forkHeight: number, tipHeight: number, reason: string) =>
      `A rede se dividiu no bloco ${forkHeight}. Outro ramo, que agora chega ao bloco ${tipHeight}, tem mais trabalho de mineração por trás, mas ${reason}. Isso é mais do que este app segue sem perguntar.`,
    reasonTooDeep: (blocks: number) =>
      `segui-lo desfaria os últimos ${blocks} blocos que esta carteira segue`,
    reasonTooFar: (blocks: number) =>
      `ele avança ${blocks} blocos além da divisão, longe demais para este app verificar os stakes criados nele`,
    attackerWarning:
      "Um atacante que controle seus nós poderia mostrar a você um ramo assim. Aprove só se você souber que a rede realmente passou para ele, por exemplo pelos anúncios do projeto Keystead ou pelo seu próprio nó completo. Se não tiver certeza, não aprove: atualize o app, ou mude para o modo nó completo.",
    splitAt: (hash: string) => `Divisão em: ${hash}`,
    otherBranchAt: (hash: string) => `Outro ramo agora em: ${hash}`,
    approveHint:
      "O bloco da divisão continua o mesmo; o bloco mais novo do outro ramo muda conforme ele cresce. Aprovar cobre esse ramo até o bloco mostrado.",
    typeToApprove: "Para aprovar, digite {words}",
    approve: "Aprovar",
    typeTheWords: "Digite as palavras para aprovar.",
    checkedHere: "Verificado aqui",
    whatThisAppChecks: "O que este app verifica",
    checksVerified: "O trabalho de mineração e os votos dos stakers, em todo bloco que a carteira segue",
    checksWorkOnly: (from: number | null) =>
      `O trabalho de mineração e os votos dos stakers, mas desde o bloco ${from} os blocos contam como garantidos só pela mineração: o app ficou fechado por muito tempo, então esses stakers podem ter vendido suas chaves desde então, e poucos nós em redes diferentes concordaram. Uma atualização do app cobre esses blocos.`,
    checkingStartedAt: "A verificação começou em",
    firstBlock: "O primeiro bloco",
    startedFrom: (block: number | null) =>
      `Bloco ${block}, o checkpoint que vem com esta versão do app`,
    otherBranches: "Outros ramos",
    noHeavierBranch: "Nenhum com mais trabalho de mineração",
    heavierPending: (height: number | null) =>
      `Um ramo mais pesado está esperando verificações (até o bloco ${height}). Enquanto isso, a carteira fica no ramo que verificou.`,
    needsApproval: "Uma divisão profunda está esperando sua aprovação (abaixo).",
    updateNeeded: "Atualização necessária",
    upgradeFrom: (block: number) =>
      `A partir do bloco ${block}, o registro dos stakers não bate com o que esta versão calcula, mesmo com todas as provas presentes. A rede pode estar usando uma regra que esta versão não conhece. A carteira fica no último bloco que conseguiu verificar.`,
    appVersion: "Versão do app",
    checkpointOutdated:
      "O checkpoint dela tem mais de 90 dias. Atualize o app para continuar verificando seu saldo.",
    heading: "Nó",
    network: "Rede",
    mode: "Modo",
    modeLight:
      "Leve: cabeçalhos, filtros de bloco e os votos dos stakers vindos dos seus nós, verificados aqui",
    modeFull: "Nó completo: todos os blocos baixados e verificados neste computador",
    ownKey: "A chave deste nó",
    bestBlock: "Melhor bloco",
    bestBlockAt: (height: number, time: string) => `${height}, às ${time}`,
    bestBlockHash: "Hash do melhor bloco",
    walletCheckedUpTo: "Carteira verificada até",
    walletHeight: (height: number) => `bloco ${height}`,
    waitingTransactions: "Transações esperando um bloco (visão deste nó)",
    maybeCancelled: "Blocos que os stakers podem ter cancelado",
    none: "Nenhum",
    uncertainBlocks: (n: number) =>
      `${n}: mais antigos que o checkpoint deste app, então decididos pelo que a maioria dos seus nós informou, não verificados aqui`,
    paymentsOnTheirWay: "Pagamentos a caminho",
    queueIncomplete:
      "A lista de pagamentos em espera de um nó veio incompleta, então um pagamento para você pode não aparecer até entrar em um bloco.",
    lastSyncWithNews: "Última sincronização com novidades",
    lastSync: (time: string, height: number, checked: number, downloaded: number, undone: number) =>
      `${time}: até o bloco ${height}, ${checked} filtros de bloco verificados, ${downloaded} blocos baixados${undone > 0 ? `, ${undone} desfeitos em uma reorganização` : ""}`,
    nothingNew: "Nada de novo desde que a carteira foi aberta.",
    lastSyncProblem: "Último problema de sincronização",
    nodesInUseCount: (n: number) => `Nós em uso (${n})`,
    peersCount: (n: number) => `Pares (${n})`,
    bannedNodes: "Deixados de lado por uma hora depois de enviar dados que não conferiram: {nodes}",
    encryptionLight:
      "Toda conexão com seus nós é criptografada. Cada nó prova uma chave: a identidade dele, mantida de uma inicialização para a outra. Se o operador dele ler para você uma chave diferente, alguém pode estar no meio.",
    encryptionFull:
      "Toda conexão com outros nós é criptografada. Um nó ao qual nos conectamos prova a chave dele: a identidade dele, mantida de uma inicialização para a outra. Se o operador dele ler para você uma chave diferente, alguém pode estar no meio. A chave de um nó ou carteira que se conectou a nós não é uma identidade: o Keystead cria uma nova a cada vez.",
    notConnected: "Sem conexão com nenhum outro nó.",
    nodesInUse: "Nós em uso",
    address: "Endereço",
    direction: "Direção",
    theirBlock: "Bloco deles ao conectar",
    key: "Chave",
    clientPeer: "Uma carteira leve ou app de chat conectado a nós",
    inboundPeer: "Eles se conectaram a nós",
    outboundPeer: "Nós nos conectamos a eles",
    chatRelays: "Relays de chat",
    relayKeysIntro:
      "A chave que cada um dos seus relays de chat provou quando foi visto pela primeira vez. O chat só lê um relay enquanto ele mostrar a mesma chave. Peça ao operador dele que leia a dele para você (um nó Keystead a mostra ao iniciar); se não forem iguais, remova o relay.",
    relayKeys: "Chaves dos relays de chat",
    notSeenYet: "Ainda não visto",
    log: "Registro",
    logIntro:
      "O que o app fez desde que a carteira foi aberta, do mais novo para o mais antigo: os últimos 500 eventos, guardados só na memória e apagados quando a carteira é bloqueada. Ficam de fora endereços, valores, IDs de transação, senhas e palavras de recuperação, e qualquer coisa que aponte para o seu dinheiro na blockchain. Ele mostra quando as coisas aconteceram, então compartilhe só com alguém de confiança, como em um relatório de erro que você mesmo enviar.",
    copied: "Copiado",
    copyLog: "Copiar o registro",
    nothingLogged: "Nada registrado ainda.",
    logLines: "Linhas do registro",
    console: "Console",
    consoleNeedsFull:
      "O console lê do próprio nó deste computador, então exige o modo nó completo. Você pode mudar em Configurações, em Conexão.",
    consoleIntro:
      "Lê do próprio nó deste computador, por exemplo {info} ou {block} seguido de um hash de bloco. Ele não consegue enviar, minerar nem alterar nada: pagamentos passam por Enviar dinheiro. Nada digitado aqui é salvo.",
    command: "Comando",
    running: "Executando…",
    run: "Executar",
    consoleOutput: "Saída do console",
  },
  updates: {
    networkNames: {
      mainnet: "rede principal",
      testnet: "rede de teste",
      regtest: "rede de teste local",
    },
    notChecked: "Ainda não verificado.",
    checkedJustNow: "Verificado agora mesmo.",
    checkedMinutesAgo: (minutes: number) => `Verificado há ${minutes} min.`,
    checkedHoursAgo: (hours: number) => `Verificado há ${hours} h.`,
    checkedOn: (date: string) => `Verificado em ${date}.`,
    checkingBuild: "Verificando esta versão…",
    notSwitchedOn: "As atualizações ainda não estão ativadas nesta versão.",
    ready: (version: string) =>
      `A versão ${version} está pronta. Assinada pela equipe Keystead · assinatura verificada ✓`,
    checkingForNew: "Procurando uma nova versão…",
    upToDate: (checked: string) => `Atualizado. ${checked}`,
    heading: "Atualizações",
    updateNow: "Atualizar agora",
    notSwitchedOnTitle: "As atualizações não estão ativadas nesta versão",
    checking: "Verificando…",
    checkNow: "Verificar agora",
    whatsNew: (version: string) => `Novidades da versão ${version}`,
    confirmTitle: (version: string) => `Atualizar para o Keystead ${version}?`,
    updating: "Atualizando…",
    updateAndRestart: "Atualizar e reiniciar",
    notNow: "Agora não",
    autoCheck: "Procurar atualizações automaticamente",
    backgroundNote:
      "Novas versões são baixadas em segundo plano e a assinatura delas é verificada. Nada é instalado até você apertar Atualizar agora.",
    onlyFromApp:
      "As atualizações só vêm de dentro deste app e são sempre assinadas pela equipe Keystead. Nunca instale uma atualização do Keystead a partir de um link que alguém enviar para você.",
    updateKeystead: "Atualize o Keystead.",
    fromTeam: "Da equipe Keystead.",
    dismissLabel: "Dispensar esta mensagem",
    dismiss: "Dispensar",
    criticalKicker: "Mensagem importante da equipe Keystead",
    pleaseUpdate: "Por favor, atualize o Keystead",
    remindLater: "Lembrar mais tarde",
    criticalFine:
      "Esta mensagem é assinada pela equipe Keystead e foi verificada por este app. A equipe nunca pede suas palavras de recuperação nem sua senha.",
  },
  details: {
    sent: (amount: string) => `Você enviou ${amount}`,
    movedToSelfUnknown: "Você moveu dinheiro para outro endereço seu",
    movedToSelf: (amount: string) => `Você moveu ${amount} para outro endereço seu`,
    mined: (amount: string) => `Você ganhou ${amount} minerando`,
    stakingReward: (amount: string) => `Você ganhou ${amount} pelos votos dos seus stakes`,
    staked: (amount: string) => `Você colocou ${amount} em staking`,
    unstaked: (amount: string) => `Você retirou ${amount} do staking`,
    onItsWay: (amount: string) => `${amount} está a caminho de você`,
    received: (amount: string) => `Você recebeu ${amount}`,
    waitingForConfirmation: "Aguardando confirmação",
    confirmingReceived: "Confirmando, cerca de um minuto. Você não pode gastar até ser confirmado.",
    confirming: "Confirmando, cerca de um minuto.",
    confirmed: "Confirmado",
    final: "Definitivo",
    inBlock: (block: number | null) => `No bloco ${block}.`,
    cantBeReversedSuffix: " Não pode ser revertido.",
    // Blocks come about a minute apart.
    finalIn: (n: number) =>
      plural("pt-BR", n, {
        one: "Definitivo em cerca de um minuto: a partir daí, não pode ser revertido.",
        other: `Definitivo em cerca de ${n} minutos: a partir daí, não pode ser revertido.`,
      }),
    possiblyCancelled: "Possivelmente cancelado",
    possiblyCancelledText:
      "Os stakers podem ter votado para cancelar este bloco. Ele é mais antigo do que o ponto onde esta versão do app começa a verificar, então ela seguiu o que a maioria dos seus nós informou. Considere isto não definitivo; o modo nó completo verifica por conta própria.",
    notSpendableYet: "Ainda não disponível para gastar",
    spendableIn: (n: number) =>
      plural("pt-BR", n, {
        one: `Disponível para gastar em cerca de ${n} minuto (falta ${n} bloco).`,
        other: `Disponível para gastar em cerca de ${n} minutos (faltam ${n} blocos).`,
      }),
    unstakedUnlock:
      "As moedas retiradas do staking são desbloqueadas cerca de um dia depois. Ganhar, na barra lateral, mostra exatamente quando.",
    copyFailed: "Não foi possível copiar. Selecione o ID e copie manualmente.",
    didNotGoThrough: "Este pagamento não foi concluído",
    noLongerShowing: "Não aparece mais",
    loading: "Carregando…",
    receivedGone:
      "Este pagamento não está mais a caminho. Quem enviou pode tê-lo cancelado ou substituído. Nada saiu da sua carteira.",
    ownPaymentDropped:
      "A rede o descartou antes de ele entrar em um bloco, e o dinheiro aparece de volta na sua carteira. Até você fazer outro pagamento, ele ainda poderia ser concluído se alguém na rede o repassar. Seu próximo pagamento usa parte do mesmo dinheiro, então só um dos dois pode ser concluído, e você pode enviar de novo com segurança.",
    notInHistory: "Esta transação não está no histórico da sua carteira.",
    toSelfPending:
      "Ela está esperando um bloco de novo, então quanto foi para aquele endereço e quanto voltou como troco aparece quando ela for confirmada. Só a taxa da rede saiu da sua carteira.",
    onlyFeeLeft: "Só a taxa da rede saiu da sua carteira.",
    when: "Quando",
    to: "Para",
    recipientAddress: "Endereço de destino",
    recipientNotRecorded:
      "Não registrado neste computador. A carteira guarda a quem você pagou só para pagamentos enviados deste computador.",
    paidToYourAddress: "Pago ao seu endereço",
    networkFee: "Taxa da rede",
    totalLeft: "Total que saiu da sua carteira",
    confirmations: "Confirmações",
    transactionId: "ID da transação",
    copied: "Copiado",
    copyId: "Copiar ID",
  },
  connection: {
    /**
     * Said wherever light mode can be chosen (ADR 0034, "The limit of a light
     * wallet", as changed by header-v4 §4.6: the votes are checked here now).
     */
    lightWarning:
      "O modo leve usa nós de outras pessoas. Ele mesmo verifica o trabalho de mineração e os votos dos " +
      "stakers, mas não consegue ver tudo o que um nó completo vê. Se todos os nós que você usa forem do " +
      "mesmo atacante, ou se alguém com muito poder de mineração e chaves antigas de stakers mantiver uma " +
      "blockchain secreta por mais de um dia, mais ou menos, ele poderia ver pagamentos que o resto da rede " +
      "recusa. Mantenha valores grandes no modo nó completo. Mineração e novos stakes também exigem o modo " +
      "nó completo.",
    /** The honest limit of the check after time away (header-v4 §4.5, "Staleness"). */
    lightAwayNote:
      "Depois que o app fica fechado por mais de cerca de 9 horas e meia, ele só considera os votos dos stakers " +
      "verificados se pelo menos 4 nós em redes diferentes concordarem sobre os blocos mais novos. Isso " +
      "dificulta que um único atacante o engane, mas não prova nada. Se poucos concordarem, o app trata " +
      "esses blocos como garantidos só pela mineração até que uma atualização do app os cubra. " +
      "Cadastre pelo menos 4 nós em redes diferentes para evitar isso.",
    /** Said when light mode's list is the built-in seed nodes (ADR 0083). */
    seedsNote:
      "Estes são os nós iniciais do Keystead, mantidos pelo projeto Keystead. Adicione também nós mantidos por " +
      "outras pessoas, para não depender de um único operador.",
    /** Said beside the switch that makes this computer findable (ADR 0084). */
    acceptNote:
      "Outros nós poderão então se conectar a este computador e informar o endereço de internet dele a nós novos, " +
      "o que ajuda a rede a crescer. Seu endereço se torna público. Ativado, a não ser que você desative.",
    upnpNote:
      "Se o seu roteador permitir, o app pede para ele abrir uma porta, para que nós fora da sua casa possam " +
      "alcançar este. Desative isto para configurar seu roteador você mesmo.",
    legend: "Como este app se conecta",
    full: "Nó completo neste computador (recomendado): verifica cada bloco por conta própria",
    light: "Modo leve: inicia rápido e usa pouco espaço em disco, usando nós de outras pessoas",
    nodesToUse: "Nós a usar",
    nodesToConnect: "Nós aos quais se conectar (opcional)",
    nodesHint: "Um por linha, como 192.0.2.7:39333.",
    helpNetwork: "Ajudar a rede: deixar outros nós se conectarem a este computador",
    openPort: "Abrir uma porta no meu roteador automaticamente (UPnP)",
    countStats: "Contar este nó nas estatísticas da rede Keystead",
    reachTitle: "Outros nós não conseguem chegar a este computador",
    reachBody:
      "A carteira funciona normalmente e se conecta a outros nós. Mas nós de fora não conseguem se conectar a ela, então este computador não ajuda nós novos a encontrar a rede e não pode funcionar como nó auxiliar. Normalmente quem impede é o Firewall do Windows ou o roteador.",
    firewallAllow: "Permitir o Keystead no Firewall do Windows",
    firewallAllowNote: (port: number) =>
      `O Windows pede permissão uma vez. A regra deixa entrar só o Keystead, na porta ${port}, e só em redes privadas.`,
    firewallDone: "O Keystead está permitido no Firewall do Windows em redes privadas.",
    privateHow:
      "O Windows costuma marcar a rede de casa como pública, onde a regra não vale. Numa rede de confiança, como a de casa, marque-a como privada: Configurações, Rede e Internet, sua conexão Wi-Fi ou Ethernet, Tipo de perfil de rede, Privada.",
    routerHow: (port: number) =>
      `Seu roteador: encaminhe a porta TCP ${port} para este computador (geralmente em Encaminhamento de portas ou Servidor virtual) ou ative o UPnP.`,
    manualHow:
      "Prefere fazer à mão? Segurança do Windows, Firewall e proteção de rede, Permitir um aplicativo pelo firewall, Alterar configurações: marque Privada ao lado do Keystead (use Permitir outro aplicativo se ele não aparecer).",
    otherSystemsHow: (port: number) =>
      `Para resolver, permita conexões TCP de entrada na porta ${port} no firewall deste computador e encaminhe essa porta para este computador no roteador (ou ative o UPnP lá).`,
    countStatsNote:
      "Uma vez por dia este computador se conecta a um dos servidores semente da Keystead para avisar que está online, com um ID aleatório para aquele dia e a versão que executa. O servidor vê o endereço de internet deste computador naquele momento, registra só o país e não guarda nenhum endereço; nada liga um dia ao seguinte. É assim que a página Rede conta os nós. Desativado, a visita diária também para.",
    oneNode:
      "Com um só nó, os totais do pool e a taxa de rendimento do staking não são mostrados. Adicione um segundo nó para vê-los.",
    save: "Salvar configurações de conexão",
    restarting: "Reiniciando…",
    restartNow: "Reiniciar agora",
    saved: "Salvo.",
    lightAfterRestart: "O modo leve começa depois de reiniciar.",
    fullAfterRestart: "O modo nó completo começa depois de reiniciar.",
    nodeListAfterRestart: "A lista de nós é usada depois de reiniciar.",
    lockedFirstSuffix: " Sua carteira é bloqueada antes; seu dinheiro não é afetado.",
    saveFirst: "Salve suas mudanças primeiro: reiniciar usa o que está salvo.",
  },
  addressBook: {
    whoAreYouPaying: "Para quem você está pagando?",
    done: "Concluído",
    editAddressBook: "Editar agenda de endereços",
    remove: (name: string) => `Remover ${name}`,
    someoneNew: "+ Alguém novo",
    saveToAddressBook: "Salvar na agenda de endereços",
    theirName: "Nome da pessoa",
    namePlaceholder: "Dê um nome, como Mãe ou Poupança",
    labelFor: (address: string) => `Etiqueta para ${address}`,
    labelPlaceholder: "Etiqueta, como Aluguel ou Mineração",
    saveLabel: "Salvar etiqueta",
    myAddresses: "Meus endereços",
    noLabel: "Sem etiqueta",
    shownNow: "Mostrado agora",
    paid: "Recebeu pagamento",
    notPaidYet: "Ainda sem pagamento",
    showAddress: "Mostrar este endereço",
    changeLabel: "Mudar etiqueta",
    addLabel: "Adicionar uma etiqueta",
    labelForNew: "Etiqueta para um novo endereço",
    newAddress: "Novo endereço",
    privacyNote:
      "Usar um endereço novo para cada pessoa deixa seu histórico mais privado. Todo endereço vem da sua única frase de recuperação, e as etiquetas ficam neste computador.",
  },
  sendChoices: {
    customRateError: (max: number) =>
      `Digite um número inteiro de unidades base por byte, de 1 a ${max}.`,
    legend: "Taxa e moedas (Avançado)",
    networkFee: "Taxa da rede",
    low: "Baixa",
    lowHint:
      "1 unidade base por byte, o mínimo da rede. Quando a rede está ocupada, o pagamento pode esperar, ou ser descartado e nem ser enviado; nesse caso, o dinheiro volta para sua carteira.",
    normal: "Normal",
    normalHint: "2 unidades base por byte. É o que o Modo simples usa.",
    high: "Alta",
    highHint: "5 unidades base por byte. Passa na frente de taxas menores quando os blocos estão cheios.",
    custom: "Personalizada",
    customHint: (max: number) => `Sua própria taxa, de 1 a ${max} unidades base por byte.`,
    feeRate: "Taxa (unidades base por byte)",
    chooseCoins: "Escolher quais moedas gastar",
    chooseCoinsHint: "Se não, a carteira escolhe o menor número de moedas necessário.",
    yourCoins: "Suas moedas",
    privacyNote:
      "Gastar várias moedas juntas mostra a qualquer pessoa que olhe a blockchain que elas pertencem à mesma pessoa. Todas as moedas que você marcar são gastas; o que sobrar volta para você como troco.",
    loadingCoins: "Carregando suas moedas…",
    noCoins: "Você ainda não tem moedas.",
    confirmations: (n: number) =>
      plural("pt-BR", n, { one: `${n} confirmação`, other: `${n} confirmações` }),
    maturing: (blocks: number) =>
      plural("pt-BR", blocks, {
        one: `Recompensa de mineração, disponível para gastar em mais ${blocks} bloco`,
        other: `Recompensa de mineração, disponível para gastar em mais ${blocks} blocos`,
      }),
    unlocking: (blocks: number) =>
      plural("pt-BR", blocks, {
        one: `Retirado do staking, disponível para gastar em mais ${blocks} bloco`,
        other: `Retirado do staking, disponível para gastar em mais ${blocks} blocos`,
      }),
    coinsChosen: (n: number) =>
      plural("pt-BR", n, {
        one: `${n} moeda escolhida: {total}, antes da taxa.`,
        other: `${n} moedas escolhidas: {total}, antes da taxa.`,
      }),
  },
  signMessage: {
    copyFailed: "Não foi possível copiar. Selecione a assinatura e copie manualmente.",
    signWarning:
      "Só assine palavras que você mesmo escreveu e entende. Uma assinatura não consegue mover dinheiro, mas pode ser usada para alegar que você concordou com algo.",
    signWith: "Assinar com este endereço seu",
    message: "Mensagem",
    messageHint: (count: number) =>
      `Até 1.000 caracteres (${count} até agora). É assinada exatamente como está escrita.`,
    approveNote:
      "Depois, seu computador pede, em uma janela própria, que você aprove exatamente estas palavras. Nada é assinado até você aprovar lá.",
    sign: "Assinar",
    signature: "Assinatura",
    signatureHint: "Envie isto junto com a mensagem e seu endereço.",
    copied: "Copiado",
    copySignature: "Copiar assinatura",
    theirAddress: "O endereço da pessoa",
    theMessage: "A mensagem",
    theMessageHint:
      "Exatamente como a pessoa enviou: cada espaço e cada linha contam. Quebras de linha são lidas como quebras de linha simples (LF).",
    theSignature: "A assinatura",
    check: "Verificar",
    valid:
      "✓ Válida. Esta mensagem foi assinada por quem controla este endereço. Mas qualquer pessoa pode repassar uma assinatura: para conferir que a pessoa com quem você está falando é dona do endereço, peça que ela assine uma frase escolhida por você.",
    notValid:
      "✗ Inválida. A assinatura não corresponde a esta mensagem e a este endereço. Não confie nela.",
    heading: "Assinar ou verificar uma mensagem",
    intro: "Prove que você é dono de um endereço sem mover dinheiro, ou confira a prova de outra pessoa.",
    signOrVerify: "Assinar ou verificar",
    signWithMine: "Assinar com meu endereço",
    verifyOther: "Verificar outra pessoa",
  },
  scanQr: {
    paymentIntro:
      "Aponte a câmera para um endereço ou pedido de pagamento, ou use uma foto dele. Você ainda vai conferir tudo antes de qualquer coisa ser enviada.",
    cameraNotAllowed:
      "O acesso à câmera não foi permitido. Você pode permitir nas configurações do sistema, ou usar uma foto.",
    cameraFailed: "Não foi possível iniciar a câmera. Você pode usar uma foto.",
    noCodeFound:
      "Nenhum código QR foi encontrado nessa foto. Tente uma foto mais de perto, ou recorte só o código.",
    heading: "Ler um código QR",
    startingCamera: "Iniciando a câmera…",
    useCamera: "Usar a câmera",
    cameraOn: "Câmera ligada",
    cameraView: "Imagem da câmera",
    choosePicture: "Escolher uma foto",
    pasteHint: "Ou cole uma captura de tela aqui (Ctrl+V).",
    close: "Fechar",
  },
  rawTransaction: {
    kinds: {
      pay: "Pagamento",
      stake: "Stake",
      unbonding: "Retirado do staking, desbloqueando",
      data: "Dados (sem moeda)",
      extension: "Reservado para uma atualização futura",
    },
    notOnNode:
      "O nó deste computador não tem esta transação no momento. Se ela acabou de ser confirmada, tente de novo daqui a pouco.",
    copied: "Copiado.",
    copyFailed: "Não foi possível copiar. Selecione o texto e copie manualmente.",
    saved: "Salvo.",
    label: "Transação bruta",
    hide: "Ocultar a transação bruta",
    show: "Mostrar a transação bruta",
    summary: (size: number, version: number, lockTime: number) =>
      `${size} bytes · versão ${version} · lock time ${lockTime}`,
    coinbaseSuffix: " · uma recompensa de bloco: não gasta nenhuma moeda",
    spends: "Gasta",
    inputs: "Entradas",
    yourCoin: (amount: string | null) => `Sua moeda, ${amount} KSTD`,
    notYourCoin: "Não é sua moeda",
    pays: "Paga",
    outputs: "Saídas",
    yoursSuffix: " · sua",
    rewardsTo: "Recompensas para {address}",
    hex: "Hex",
    copyHex: "Copiar hex",
    saveFile: "Salvar como arquivo",
  },
  notices: {
    neverAsks:
      "O Keystead nunca envia uma notificação pedindo suas palavras de recuperação ou sua senha. Se você vir uma, é golpe.",
    heading: "Notificações",
    backToWallet: "Voltar à carteira",
    empty: "Nenhuma notificação desde que você abriu a carteira.",
    security: "Segurança",
    isNew: "(nova)",
    openSettings: "Abrir Configurações",
    openChat: "Abrir o chat",
    listScope:
      "Esta lista cobre o tempo em que a carteira ficou aberta, e é apagada quando você a bloqueia.",
  },
};
