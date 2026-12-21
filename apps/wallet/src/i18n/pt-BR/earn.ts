// Draft translation (pt-BR), not yet checked by a native speaker.
import type { Messages } from "../en";
// Strings for screens/Stake.tsx, Mine.tsx, MineAsic.tsx.
import { plural } from "../plural";

export const earn: Messages["earn"] = {
  comingSoon: "Em breve",
  stake: {
    aboutAMinute: "cerca de um minuto",
    aboutMinutes: (n: number) =>
      plural("pt-BR", n, { one: `cerca de ${n} minuto`, other: `cerca de ${n} minutos` }),
    aboutHours: (n: number) =>
      plural("pt-BR", n, { one: `cerca de ${n} hora`, other: `cerca de ${n} horas` }),
    aboutDays: (n: number) => plural("pt-BR", n, { one: `cerca de ${n} dia`, other: `cerca de ${n} dias` }),
    startText: (startBlock: string, wait: string, minStakes: number, lockBy: string, age: string) =>
      `As recompensas de staking começam no bloco ${startBlock}, daqui a ${wait}, quando pelo menos ${minStakes} stakes contarem. Você já pode fazer staking: stakes confirmados até o bloco ${lockBy} (${age} antes) são antigos o bastante para render desde o início.`,
    finalityOn: "Este computador também assina os votos de finalidade do seu stake, que tornam os blocos definitivos.",
    finalityWatching: (wait: string) =>
      `Verificando se nenhum outro computador assina com sua chave de staking antes que este comece (${wait}). Se outro computador com suas palavras de recuperação assinar, este para sozinho. Dois que comecem no mesmo instante ainda poderiam assinar os dois, então mantenha a assinatura em um só computador.`,
    finalityConfirmingGroups: (groups: number) =>
      `Antes de assinar, esta carteira espera até que computadores em 4 redes diferentes confirmem a blockchain (${groups} até agora).`,
    finalityConfirming: (groups: number, seeds: number) =>
      `Antes de assinar, esta carteira espera até que computadores em 4 redes diferentes confirmem a blockchain (${groups} até agora), ou que 2 servidores semente da Keystead confirmem (${seeds} até agora).`,
    finalityNoSeeds: (groups: number) =>
      `Esta carteira ainda não está assinando. Antes de assinar, computadores em 4 redes diferentes, ou 2 servidores semente da Keystead, precisam confirmar a blockchain. Até agora ${groups} confirmam, e nenhum servidor semente pode ser alcançado. Ela começa sozinha quando alcançá-los. Verifique sua conexão com a internet.`,
    finalityConflict:
      "Esta carteira não está assinando: um computador ao qual ela se conecta mostra outra versão da blockchain. Ela espera até que nenhum mostre e verifica de novo antes de assinar.",
    finalityWatchingLong: (wait: string) =>
      `É a primeira vez que assina neste computador, então verifica por mais tempo se nenhum outro computador assina com sua chave de staking (${wait}). Se outro computador com suas palavras de recuperação assinar, este para sozinho. Mantenha a assinatura em um só computador.`,
    finalityStopped:
      "A assinatura de finalidade parou: sua chave de staking assinou um voto em outro computador. Só um computador pode assinar por vez, ou seu stake pode ser queimado. Pare de assinar no outro computador primeiro, depois assine neste.",
    finalityOff:
      "Este computador não assina os votos de finalidade do seu stake (os votos que tornam os blocos definitivos). Exatamente um computador deve assinar pelo seu stake: escolha este só se nenhum outro computador com suas palavras de recuperação estiver assinando.",
    staked: "Em staking",
    unlockingStarted: "Desbloqueio iniciado",
    stakedDone: (amount: string) =>
      `${amount} KSTD estão sendo bloqueados. Eles aparecem como em staking quando a rede confirmar, normalmente em um ou dois minutos.`,
    unlockingDone: (amount: string, wait: string) =>
      `${amount} KSTD estão sendo desbloqueados. Você pode gastá-los em ${wait}.`,
    done: "Concluído",
    checkStake: "Confira antes de fazer staking",
    checkUnstake: "Confira antes de retirar do staking",
    stakeConfirm: (fee: string, wait: string) =>
      `Você está bloqueando {amount} em staking, com uma taxa da rede de ${fee} KSTD. As moedas continuam suas, mas você não pode gastá-las enquanto estiverem em staking. Para recuperá-las, você retira do staking, e o desbloqueio leva ${wait}.`,
    unstakeConfirm: (fee: string, wait: string) =>
      `Você está desbloqueando este stake. Depois da taxa da rede de ${fee} KSTD, {amount} ficará disponível para gastar em ${wait}. Até lá, não pode ser gasto nem colocado em staking de novo.`,
    goBack: "Voltar",
    approveInWindow: "Aprove na janela que abriu…",
    stakeNow: "Fazer staking agora",
    unstakeNow: "Retirar do staking agora",
    notVerified: " (informado pelos nós, não verificado)",
    needsFullNode:
      "O staking exige o modo nó completo. As moedas em staking rendem votando em blocos novos, e no modo leve este app não consegue verificar os blocos em que votaria. Você pode mudar em Configurações, em Conexão. As moedas que você já colocou em staking continuam suas, e você ainda pode desbloqueá-las.",
    howMuch: "Quanto você quer colocar em staking?",
    intro: (wait: string) =>
      `O staking bloqueia parte das suas moedas para ajudar a manter a rede Keystead segura. As moedas bloqueadas continuam na sua carteira e continuam suas. Você pode desbloqueá-las quando quiser; o desbloqueio leva ${wait}.`,
    aboutADay: "cerca de um dia",
    rewardsOff:
      "As recompensas de staking ainda não estão ativadas nesta versão. Você pode fazer e retirar staking para experimentar, mas por enquanto as moedas em staking não rendem nada.",
    rateUnavailable:
      "A taxa de rendimento atual do staking não está disponível no momento. Seus stakes recebem cada vez que um dos votos deles entra em um bloco, então mantenha o app aberto.",
    paysOnceVoting:
      "O staking começa a render quando a votação começar nesta rede. Até lá, as moedas em staking não rendem nada.",
    paysAbout: (apr: string, unverified: string) =>
      `O staking rende cerca de ${apr}% ao ano agora${unverified}. A taxa cai quando mais pessoas fazem staking e sobe quando menos fazem. Seus stakes recebem cada vez que um dos votos deles entra em um bloco, então mantenha o app aberto.`,
    amountLabel: "Quanto colocar em staking (KSTD)",
    amountHint: (min: string, max: string) =>
      `Pelo menos ${min} KSTD. Você pode colocar até ${max} KSTD em staking, menos uma pequena taxa da rede.`,
    nameLabel: "Dê um nome ao seu stake (opcional)",
    nameHint: "Para você lembrar para que é, como Férias. Só neste computador.",
    review: "Revisar",
    stakeFallbackName: "Stake",
    rename: "Renomear",
    nameIt: "Dar um nome",
    stakeName: "Nome do stake",
    saveName: "Salvar nome",
    amount: "Valor",
    perYear: "Estimativa por ano",
    perYearAbout: (amount: string) => `cerca de ${amount} KSTD`,
    nothingYet: "Nada ainda",
    earnsBy: "Rende por",
    thisComputer: "Este computador",
    howItEarns: "Como rende",
    whileOpen: "Enquanto o app está aberto",
    whileOpenText: "Este computador vota pelo stake. Mantenha o app aberto para ganhar.",
    helperNode: "Nó auxiliar",
    helperNodeText:
      "Um computador sempre ligado, escolhido por você, vota por você, por uma pequena taxa. Suas moedas nunca saem da sua carteira.",
    stakeMore: "Colocar mais em staking: criar um novo stake",
    stakeDetailsLabel: "Detalhes do stake",
    stakeDetails: (id: string, lockedAt: number, countsFrom: number) =>
      `${id} · bloqueado no bloco ${lockedAt} · conta a partir do bloco ${countsFrom}`,
    unstakeNote: (wait: string) =>
      `Retirar do staking para de render na hora. As moedas ficam disponíveis para gastar em ${wait}.`,
    unstake: "Retirar do staking",
    title: "Ganhe com staking",
    moreWaysLabel: "Mais formas de ganhar:",
    moreWays: "{label} coloque moedas em um pool e ganhe taxas de negociação",
    atAGlance: "Resumo do staking",
    stakedFigure: "Em staking",
    available: "Disponível para staking",
    currentRate: "Taxa atual",
    rateAYear: (apr: string) => `${apr}% ao ano`,
    notPayingYet: "Ainda não está rendendo",
    changesWithStake: (unverified: string) => `Muda conforme o total em staking${unverified}`,
    startsWithVoting: "Começa quando a votação começar",
    earnedSoFar: "Ganho até agora",
    rewardsEarned: "Recompensas de staking ganhas",
    yourStakedCoins: "Suas moedas em staking",
    yourStakes: "Seus stakes",
    lightNoVotes:
      "No modo leve, seus stakes não votam, então não rendem nada. Para ganhar, mude para o modo nó completo em Configurações, em Conexão. Suas moedas em staking continuam suas de qualquer forma.",
    votingUnknown: "No momento, não se sabe se a votação já começou.",
    votingOn: (n: number) =>
      plural("pt-BR", n, {
        one: `A votação está ativa. Seus stakes votaram ${n} vez desde que você abriu a carteira. Mantenha o app aberto: seus stakes só podem votar enquanto ele estiver rodando.`,
        other: `A votação está ativa. Seus stakes votaram ${n} vezes desde que você abriu a carteira. Mantenha o app aberto: seus stakes só podem votar enquanto ele estiver rodando.`,
      }),
    votingNotStarted: (minStakes: number) =>
      `A votação ainda não começou nesta rede. Ela começa quando pelo menos ${minStakes} stakes forem antigos o bastante para contar.`,
    nothingStaked: "Nada em staking.",
    startsCountingIn: (wait: string) => `Começa a contar em ${wait}`,
    counting: "Contando",
    newStake: "+ Novo stake",
    splitNote: "Divida suas moedas em stakes para objetivos diferentes. Cada um rende por conta própria.",
    unlocking: "Desbloqueando",
    nothingUnlocking: "Nada sendo desbloqueado.",
    spendableIn: (wait: string) => `Disponível para gastar em ${wait}`,
    yourHelperNode: "Seu nó auxiliar {soon}",
    helperNodeIntro:
      "Tem um computador sempre ligado? Rode um nó auxiliar para que outras pessoas possam ganhar através de você, e ganhe uma taxa sobre as recompensas delas.",
    laterVersion: "Abre em uma versão futura",
    runHelperNode: "+ Rodar um nó auxiliar",
    pickHelper: "Escolha um nó auxiliar",
    noHelpers: "Ainda não há nós auxiliares registrados na rede.",
    feeChip: (pct: string) => `taxa de ${pct}%`,
    founderRun: "Do fundador",
    carried: (carried: number, seats: number) => `${carried} de ${seats} votos incluídos nesta época`,
    noSeatsYet: "Ainda sem votos devidos nesta época",
    helperStatus: {
      working: "Funcionando",
      starting: "Começa no próximo checkpoint diário",
      degraded: "Perdeu seus votos: por enquanto não ganha taxa",
      "not working": "Parado",
      retiring: "Saindo",
    },
    helperFull: "Cheio",
    feeLineHelper: (pct: string) =>
      `Taxas: 1% da rede (fundo de desenvolvimento e fundo de liquidez) mais ${pct}% do nó auxiliar, só sobre as recompensas.`,
    feeLineOpen: "Taxas: 1% da rede (fundo de desenvolvimento e fundo de liquidez), só sobre as recompensas. Mantenha o app aberto para ganhar.",
    movesTo: (name: string, wait: string) => `Passa para ${name} em ${wait}, no próximo checkpoint diário.`,
    comesBack: (wait: string) => `Volta para este computador em ${wait}, no próximo checkpoint diário.`,
    notDelegable: "Os votos deste stake são assinados por outra chave, então o nó auxiliar não pode ser trocado aqui.",
    checkDelegate: "Passar os votos a um nó auxiliar",
    checkRevoke: "Pegar os votos de volta",
    delegateConfirm: (name: string, pct: string, fee: string, wait: string) =>
      `{amount} fica na sua carteira, e só você pode tirar do stake. ${name} assina os votos de bloco e fica com ${pct}% da recompensa de cada voto. Começa em ${wait}. Taxa da rede: ${fee} KSTD.`,
    revokeConfirm: (fee: string, wait: string) =>
      `{amount} volta a votar a partir deste computador em ${wait}. Mantenha o app aberto para ganhar. Taxa da rede: ${fee} KSTD.`,
    delegateNow: "Passar os votos",
    revokeNow: "Pegar de volta",
    commissionLabel: "Comissão",
    votesCarriedLabel: "Votos incluídos · época",
    selfStakeLabel: "Stake próprio",
    capacityLabel: "Capacidade (rumo ao limite)",
    nearlyFull: (pct: number) => `${pct}%: quase cheio`,
    verifiedTitle: "Verificado na cadeia",
    verifiedNote:
      "Todos os números são verificados na cadeia (✓). A capacidade mostra quão perto do limite um nó auxiliar está: um quase cheio não aceita muito mais.",
    chosenHelper: "Escolhido",
    delegateTo: (name: string) => `Delegar a ${name}`,
    rowHelper: "Nó auxiliar",
    rowCommission: (pct: string) => `${pct}% da recompensa de cada voto`,
    rowTakesEffect: "Começa",
    rowIn: (wait: string) => `em ${wait}`,
    noPasswordNote: "Não precisa de senha: isto não move moedas, só define quem assina seus votos.",
    burnedLabel: "Stake queimado",
    burned: "{amount} do seu stake foram queimados e não podem ser recuperados.",
    burnedWhy:
      "Sua chave de staking assinou dois votos que se contradizem. Isso acontece quando as mesmas palavras de recuperação assinam em dois computadores ao mesmo tempo, então deixe só um computador fazer staking.",
    finalitySigning: "Assinatura de finalidade",
    signingOn: "Assinatura de finalidade: ativada.",
    signingOff: "Assinatura de finalidade: desativada.",
    signingStarting: (detail: string) => `Assinatura de finalidade: iniciando. ${detail}`,
    changeInAdvanced: "Para mudar isso, ative o Modo avançado.",
    stopSigning: "Parar de assinar neste computador",
    signHere: "Assinar neste computador",
    movingSigning:
      "Para levar a assinatura para outro computador: primeiro pare de assinar aqui, depois salve o histórico de assinaturas deste computador e carregue-o no outro computador antes de assinar lá.",
    historySaved: "Histórico de assinaturas salvo.",
    historyLoaded: (votes: number, epoch: number) =>
      plural("pt-BR", votes, {
        one: `${votes} voto de finalidade carregado, até a época ${epoch}.`,
        other: `${votes} votos de finalidade carregados, até a época ${epoch}.`,
      }),
    saveHistory: "Salvar histórico de assinaturas",
    loadHistory: "Carregar histórico de assinaturas",
    signingHistory: "Histórico de assinaturas",
    breakdown: "Detalhamento do staking",
    networkStake: "Stake com direito a voto em toda a rede: {value}{note}",
    notAvailable: "indisponível",
    startsVotingLater: " (começa a votar quando a votação começar)",
    yearlyRate: "Taxa anual para stakes que votam: {value}",
    votesSinceOpened: (n: number) => `Votos dos seus stakes desde que a carteira foi aberta: ${n}`,
    stakeTiming: (age: number, unlock: number) =>
      `Os stakes contam ${age} blocos depois de bloqueados; as moedas retiradas do staking são desbloqueadas depois de ${unlock} blocos.`,
  },
  mine: {
    billion: (n: string) => `${n} bilhões`,
    million: (n: string) => `${n} milhões`,
    thousand: (n: number) => `${n} mil`,
    shares: (accepted: string, rejected: string) =>
      `Shares: ${accepted} aceitas · ${rejected} rejeitadas`,
    pausedBattery:
      "Pausado enquanto seu computador está na bateria. A mineração continua quando você ligar na tomada.",
    pausedHot: "Pausado para o seu computador esfriar. A mineração continua sozinha.",
    paused: "Pausado.",
    copyFailed: "Não foi possível copiar. Selecione o texto e copie manualmente.",
    earnByMining: "Ganhe minerando",
    needsFullNode:
      "A mineração exige o modo nó completo: um minerador cria blocos novos, então precisa da cópia da blockchain deste próprio computador. Você pode mudar em Configurações, em Conexão.",
    checking: "Verificando…",
    title: "Minerar",
    stopMining: "Parar de minerar",
    startMining: "Começar a minerar",
    stop: "Parar",
    start: "Começar",
    miningOn: "A mineração está ligada",
    miningOff: "A mineração está desligada",
    usesBoth:
      "Usa seu processador e sua placa de vídeo. Pausa automaticamente na bateria ou se o computador esquentar demais.",
    usesCpu: "Usa seu processador. Pausa automaticamente na bateria ou se o computador esquentar demais.",
    preparing: "Preparando para minerar. Isso leva alguns segundos.",
    lowMemoryFree: (gb: string) =>
      `Minerando no modo de pouca memória, mais lento. Libere cerca de ${gb} GB a mais de memória (feche outros programas) e depois pare e inicie a mineração para passar ao modo rápido.`,
    lowMemoryNeeds: (gb: string) =>
      `Minerando no modo de pouca memória, mais lento: o modo rápido precisa de cerca de ${gb} GB de memória livre e não conseguiu. Feche outros programas e depois pare e inicie a mineração.`,
    threadsSuggestion: (n: number) =>
      plural("pt-BR", n, {
        one: `O cache do seu processador comporta cerca de ${n} thread de mineração.`,
        other: `O cache do seu processador comporta cerca de ${n} threads de mineração.`,
      }),
    pausedCap: "Pausado: limite da via",
    pausedHeadline: "Pausado",
    preparingHeadline: "Preparando",
    laneCpu: "RandomX (CPU)",
    laneGpu: "KawPow (GPU)",
    atCap: (lane: string) =>
      `${lane} está no limite de 40 blocos: este tipo de mineração encontrou 40 dos últimos 100 blocos, o máximo que a rede permite de uma vez.`,
    capTryGpu: "KawPow (GPU) ainda tem espaço: ligue sua placa de vídeo em Detalhes, abaixo.",
    capTryGpuSimple: "KawPow (GPU) ainda tem espaço: você pode ligar sua placa de vídeo no modo avançado.",
    capTryCpu: "RandomX (CPU) ainda tem espaço: ligue a mineração no processador em Detalhes, abaixo.",
    capTryCpuSimple: "RandomX (CPU) ainda tem espaço: você pode ligar a mineração no processador no modo avançado.",
    capOtherOn: (lane: string) => `${lane} continua minerando.`,
    capWait: "A mineração volta sozinha assim que essa parcela cair. Não é preciso fazer nada.",
    gpuStates: {
      dag: "Placa de vídeo: criando seu conjunto de dados (DAG)… Leva cerca de um minuto ao começar a minerar e a cada uns 5 dias.",
      capped: "Placa de vídeo: aguardando, o KawPow está no limite",
      hot: "Placa de vídeo: pausada para esfriar",
      battery: "Placa de vídeo: pausada na bateria",
      paused: "Placa de vídeo: pausada",
      problem: "Placa de vídeo: teve um problema, tentando de novo",
      waiting: "Placa de vídeo: aguardando trabalho",
      mining: "Placa de vídeo: minerando",
    },
    gpuHot:
      "A placa de vídeo está pausada para esfriar. O processador continua minerando, e a placa volta sozinha.",
    gpuBattery: "A placa de vídeo fica pausada enquanto seu computador está na bateria.",
    launchWaiting: (date: string, time: string, local: string) =>
      `A mineração começa no lançamento: ${date}, ${time} UTC (${local} no seu horário). Seu minerador vai começar sozinho.`,
    launchArriving: "Sinal de lançamento chegando: a mineração começa em instantes.",
    problem: (problem: string) => `A mineração teve um problema: ${problem}`,
    gpuProblem: (problem: string) => `A placa de vídeo teve um problema: ${problem}`,
    gpuNoTempSimple:
      "Sua placa de vídeo também pode minerar, mas o driver dela não informa a temperatura, então este app não consegue pausá-la quando esquentar. Ela fica desligada, a não ser que você a ligue no Modo avançado.",
    usesBothNote:
      "A mineração usa seu processador e sua placa de vídeo. Cada um pausa sozinho se esquentar demais.",
    whereCoinsAppear:
      "As moedas que você ganha aparecem na tela Início em \"Ainda não disponível para gastar\" e passam para \"Você pode gastar agora\" cerca de 100 minutos depois que cada bloco é encontrado. A mineração para quando você bloqueia a carteira ou fecha o app.",
    miningNow: "Minerando agora",
    usingThreads: (threads: number, max: number) =>
      `Usando ${threads} das ${max} threads do seu processador`,
    speed: (tries: string) => `Velocidade: ${tries} tentativas por segundo`,
    eachTry: "Cada tentativa é um palpite para o próximo bloco. Mais tentativas, mais chances.",
    blocksFound: (n: number) => `Blocos encontrados desde que você começou: ${n}`,
    cpuTemperature: (degrees: string) => `Temperatura do processador: ${degrees} °C`,
    pausesAbove85: "A mineração pausa sozinha acima de 85 °C.",
    gpuSpeed: (tries: string) => `Placa de vídeo: ${tries} tentativas por segundo`,
    gpuBlocksFound: (n: number) => `Blocos encontrados pela placa de vídeo: ${n}`,
    howToMine: "Como você quer minerar?",
    joinPool: "Entrar em um pool {soon}",
    joinPoolText:
      "Pagamentos pequenos e regulares. Você divide as recompensas com outros mineradores. O melhor para a maioria das pessoas.",
    mineSolo: "Minerar sozinho",
    mineSoloText:
      "Fique com a recompensa inteira do bloco quando encontrar um, mas você pode esperar dias ou semanas.",
    pools: "Pools",
    poolsNotOpen:
      "Os pools ainda não estão abertos nesta rede, então não há nenhum para escolher. Começar minera sozinho com este computador.",
    colPool: "Pool",
    colPower: "Poder do pool",
    colFee: "Taxa",
    colShare: "Parcela da rede",
    colMiners: "Mineradores",
    colMinPayout: "Pagamento mínimo",
    poolsYouCanJoin: "Pools em que você pode entrar",
    largePool:
      "Este pool encontra uma grande parcela dos blocos. Escolher um pool menor ajuda a manter o Keystead descentralizado, e seus pagamentos ficam mais ou menos iguais com o tempo.",
    poolFees:
      "As taxas do pool saem das recompensas do pool. O 1% do pool oficial do Keystead vai para o fundo de desenvolvimento e para o pool de liquidez.",
    poolPays:
      "O pool oficial paga em KSTD, BTC e LTC. Quem minera Monero também pode minerar Keystead ao mesmo tempo (merge mining) pelo P2Pool, que paga XMR direto no seu próprio endereço Monero.",
    poolPaysMainnet:
      "O pool oficial paga em KSTD em todas as faixas, inclusive às máquinas de mineração. Quem minera Monero também pode minerar Keystead ao mesmo tempo (merge mining) pelo P2Pool, que paga XMR direto no seu próprio endereço Monero.",
    // Mainnet: no pool to suggest yet.
    soloLuckNoPools:
      "Minerar sozinho depende de sorte. Você pode encontrar um bloco amanhã ou passar um mês sem nenhum.",
    soloLuck:
      "Minerar sozinho depende de sorte. Você pode encontrar um bloco amanhã ou passar um mês sem nenhum. Se preferir ganhar um pouco todo dia, entre em um pool.",
    details: "Detalhes",
    threadsLabel: "Threads do processador a usar",
    threadsHint: (max: number, threads: number) =>
      `De 1 a ${max}. Deixe em branco para usar ${threads}, o que mantém o computador confortável de usar.`,
    stopCpu: "Parar de minerar no processador",
    mineCpu: "Minerar no processador",
    intensityLabel: "Intensidade da placa de vídeo",
    intensityHint: "Mais baixa deixa a tela mais fluida enquanto a placa minera, com quase a mesma velocidade.",
    intensityLow: "Baixa",
    intensityMedium: "Média",
    intensityHigh: "Alta",
    graphicsCard: "Placa de vídeo",
    gpuIntro: "Minera de uma segunda forma (KawPow) junto com o processador, e pausa sozinha acima de 85 °C.",
    gpuNoTemp:
      " O driver dela não informa a temperatura, então este app não consegue pausá-la quando esquentar: fique de olho você mesmo.",
    stopOn: (name: string) => `Parar de minerar na ${name}`,
    mineOnStopOther: (name: string) => `Minerar na ${name} (pare a outra placa primeiro)`,
    mineOn: (name: string) => `Minerar na ${name}`,
    intensityIs: (intensity: string) => `Intensidade: ${intensity}`,
    gpuTemperature: "Temperatura da placa de vídeo: {value}",
    notReportedByDriver: "não informada pelo driver",
    cpuPoolLabel: "Endereço do pool para o processador (RandomX)",
    gpuPoolLabel: "Endereço do pool para a placa de vídeo (KawPow)",
    poolHint: (name: string) => `${name}.`,
    againstNode: "Minerando contra: o nó desta carteira",
    algorithm: (algorithm: string) => `Algoritmo: ${algorithm} (CPU)`,
    modeFast: "Modo: rápido (2,3 GB de memória)",
    modeLowMemory: "Modo: pouca memória (256 MB)",
    cpuTemperatureIs: "Temperatura do processador: {value}",
    notReportedByComputer: "não informada por este computador",
    pausesOn: "Pausa na bateria e acima de 85 °C",
    otherComputer: "Minerar em outro computador",
    otherComputerText:
      "{miner} é o minerador de linha de comando do Keystead para rigs e servidores: sem taxa, e nunca precisa das suas chaves. Estas configurações pagam ao endereço de recebimento atual desta carteira. Salve-as como {file} ao lado do programa. Ele minera contra um nó Keystead ({node}), não contra este app.",
    exportSettings: "Exportar minhas configurações para o kstd-miner",
    copied: "Copiado",
    copySettings: "Copiar configurações",
  },
  asic: {
    lanes: {
      sha256d: {
        title: "Máquinas SHA-256",
        examples: "do tipo que minera Bitcoin, como uma Antminer S19 ou uma Bitaxe",
      },
      scrypt: {
        title: "Máquinas Scrypt",
        examples: "do tipo que minera Litecoin e Dogecoin, como uma Antminer L7",
      },
    },
    copyThe: (label: string) => `Copiar ${label}`,
    copied: "Copiado",
    copy: "Copiar",
    copyFailed: "Não foi possível copiar. Selecione o texto e copie manualmente.",
    passwordAnything: "Qualquer coisa serve: o pool não usa.",
    passwordAnythingParent: (coin: string) =>
      `Qualquer coisa serve: o pool não usa. Onde seus ${coin} de teste são pagos é definido abaixo, em "Receber em Bitcoin e Litecoin".`,
    examplesSentence: (examples: string) => `${examples.charAt(0).toUpperCase()}${examples.slice(1)}.`,
    mergedWith: (coinLower: string, coin: string) =>
      `Minera Keystead e ${coinLower} de teste ao mesmo tempo (rede de teste do ${coin}), sem trabalho extra para sua máquina.`,
    poolAddress: "Endereço do pool",
    worker: "Worker",
    workerHint:
      "Seu endereço Keystead, seguido de um nome para esta máquina. O que ela ganha é pago a este endereço.",
    password: "Senha",
    startingDifficulty: "Dificuldade inicial",
    startingDifficultyHint:
      "O quão difícil é cada pedaço de trabalho que o pool distribui. O pool ajusta isso sozinho para sua máquina, então deixe em branco a configuração de dificuldade da própria máquina.",
    poolPower: "Poder do pool",
    detailsLabel: (title: string) => `${title}: detalhes`,
    protocol: "Protocolo: stratum v1, no formato do Bitcoin",
    litecoinUnits: " (unidades de dificuldade do Litecoin)",
    lowestDifficulty: (d: string) => `Dificuldade mínima: ${d}`,
    difficultyAim:
      "A dificuldade mira uma share a cada 12 segundos, mais ou menos, mudando no máximo 4× de cada vez",
    versionRolling: "Version rolling (ASICBoost): máscara 1fffe000",
    extranonce: "Extranonce2: 4 bytes",
    mergedMining: "Mineração conjunta (merged mining): o bloco do Keystead na coinbase da moeda-mãe (chain ID 0x4B53)",
    title: "Tem uma máquina de mineração (ASIC)?",
    intro: (pool: string) =>
      `Uma máquina de mineração, chamada ASIC, é um aparelho separado feito para um único tipo de trabalho de mineração, muito rápido. ${pool} aceita dois tipos. Este app não controla sua máquina: digite estas configurações na própria página de configuração da máquina, aquela que você abre em um navegador.`,
    earnsWithParent:
      "Nesta rede de teste, sua máquina ganha moedas de teste sem valor: Keystead, e bitcoin ou litecoin de teste.",
    earnsKstdOnly:
      "Nesta rede de teste, sua máquina minera só Keystead e ganha moedas de teste sem valor.",
    earnsKstdOnlyMainnet: "Sua máquina minera só Keystead e recebe em KSTD.",
    machineName: "Nome da máquina",
    machineNameHint:
      "Aparece depois do seu endereço, para você distinguir as máquinas. Letras, números, - e _.",
    gettingAddress: "Obtendo seu endereço…",
    getPaid: "Receber em Bitcoin e Litecoin",
    linkLost: "O pool não tem mais seu vínculo. Vincule seus endereços de novo para receber.",
    linkedNone: "Vinculado. O pool paga a esta carteira as moedas de teste que suas máquinas ganham.",
    linkedLtc:
      "Vinculado. O pool paga a esta carteira as moedas de teste que suas máquinas ganham: Litecoin no seu endereço Litecoin.",
    linkedBtc:
      "Vinculado. O pool paga a esta carteira as moedas de teste que suas máquinas ganham: Bitcoin no seu endereço Bitcoin.",
    linkedBoth:
      "Vinculado. O pool paga a esta carteira as moedas de teste que suas máquinas ganham: Litecoin no seu endereço Litecoin, Bitcoin no seu endereço Bitcoin.",
    notLinked:
      "Sua máquina também ganha bitcoin ou litecoin de teste. Para recebê-los, vincule os endereços desta carteira ao pool. Até lá, o pool os guarda para você.",
    couldNotCheck: "Não foi possível verificar o vínculo com o pool agora.",
    btcTestnet4: "O Bitcoin é pago na testnet4 do Bitcoin, que este app ainda não mostra.",
    linkingExplained:
      "Vincular assina uma mensagem curta com seu endereço de mineração, para que só você possa escolher onde o pool paga você. Você vê as palavras exatas e as aprova antes. Isso não consegue mover dinheiro. Você precisa já ter minerado com este endereço.",
    turnOnCoins: "Ative o Bitcoin ou o Litecoin em Configurações, em Moedas, para vinculá-lo.",
    waitingApproval: "Aguardando sua aprovação…",
    linkNew: "Vincular meus novos endereços",
    link: "Vincular meus endereços",
    linked: "Vinculado.",
    heldTitle: "Guardado para você pelo pool",
    heldIntro: "Ainda não está na sua carteira: o pool guarda até pagar você. Conforme informado pelo pool.",
    maturing: (amount: string, coin: string) =>
      `${amount} ${coin} amadurecendo: de blocos encontrados recentemente, prontos depois de mais 100 blocos naquela blockchain`,
    owed: (amount: string, coin: string) => `${amount} ${coin} aguardando o próximo pagamento`,
    inPayout: (amount: string, coin: string) => `${amount} ${coin} sendo pagos a você agora`,
    noAddress: (coin: string) =>
      `O pool ainda não tem um endereço ${coin} seu. Vincule seus endereços em "Tem uma máquina de mineração (ASIC)?" para que ele possa pagar você.`,
    paidOnTestnet4: "Pago na testnet4 do Bitcoin, que este app ainda não mostra.",
  },
  helperRun: {
    entryTitle: "Seu nó auxiliar",
    entryPitch: "Tem um computador sempre ligado? Rode um nó auxiliar para que outras pessoas ganhem por meio de você e receba uma comissão sobre as recompensas delas.",
    entryButton: "+ Rodar um nó auxiliar",
    entryLine: (n: number, status: string) =>
      `${n} stakes delegados · ${status}`,
    title: "Rodar um nó auxiliar",
    intro: "Vote em blocos por outros stakers que confiam seus stakes a você e ganhe uma comissão sobre as recompensas deles, além das do seu próprio stake.",
    alwaysOn: (min: string) =>
      `É um trabalho sempre ligado. Um nó auxiliar só ganha enquanto está online e votando. Você precisa de uma máquina que fique ligada (este computador ou um servidor) e de um stake próprio de pelo menos ${min} KSTD.`,
    capNote: (cap: string, n: number) =>
      `Nenhum nó auxiliar pode reunir mais de cerca de ${cap} KSTD de stake no total (o limite de concentração, segundo a cadeia; ${n} ativos agora).`,
    notOpen: (block: number, when: string) =>
      `Os nós auxiliares abrem no bloco ${block} (${when}). Até lá nada pode ser registrado nem rodado.`,
    nameLabel: "Nome mostrado aos delegadores",
    nameHint: "Só um rótulo público: os delegadores avaliam um nó pelo histórico na cadeia, não pelo nome.",
    commissionLabel: "Comissão (%)",
    commissionHint: "Você escolhe, de 0% a 10% da recompensa de cada voto delegado. Pode mudar depois; um aumento espera cerca de uma semana.",
    payoutLabel: "Pagar minha comissão para",
    payoutHint: "Um endereço novo desta carteira, reservado para a comissão, para você ver quanto rende. Nunca a própria chave do nó.",
    stakeLabel: "Stake próprio (KSTD)",
    stakeHint: (min: string, have: string) =>
      `Fica bloqueado como stake próprio do nó: pelo menos ${min} KSTD. Você tem ${have} KSTD disponíveis.`,
    whereLabel: "Onde roda",
    thisComputer: "Neste computador",
    thisComputerNote: "O Keystead roda o nó enquanto o app está aberto e a carteira desbloqueada. Com o app fechado, o nó não vota e não ganha nada.",
    server: "Num servidor",
    serverNote: "Para ficar online 24/7. O Keystead salva um arquivo de chave criptografado para o servidor e mostra os passos. A chave nunca é mostrada nem salva sem criptografia.",
    passwordLabel: "Senha do arquivo de chave",
    passwordHint: "Pelo menos 8 caracteres. O servidor precisa dela a cada início; ela não fica guardada aqui.",
    passwordAgain: "Digite a senha de novo",
    passwordsDiffer: "As duas senhas não são iguais.",
    unreachable: "Outros nós não conseguem chegar a este computador, então um nó auxiliar aqui perderia muitos votos e ganharia pouco. Resolva antes em Configurações, Conexão, ou rode-o num servidor.",
    noFee: "Sem taxa: seu stake próprio é o compromisso que registra você.",
    step1: "1. Bloquear o stake próprio",
    step2: "2. Registrar o nó",
    step2Wait: "Registre quando o stake próprio estiver num bloco (um ou dois minutos).",
    reviewStake: (amount: string, fee: string) =>
      `Bloquear ${amount} KSTD como stake próprio do nó. Taxa de rede: ${fee} KSTD. As moedas continuam na sua carteira; só você pode tirá-las do stake.`,
    reviewRegister: (name: string, commission: string, fee: string) =>
      `Registrar ${name} com comissão de ${commission}%. Taxa de rede: ${fee} KSTD; nenhuma outra moeda se move.`,
    reviewUpdate: (commission: string, fee: string) =>
      `Mudar a comissão para ${commission}%. Taxa de rede: ${fee} KSTD.`,
    reviewRetire: (fee: string) =>
      `Aposentar seu nó auxiliar. Taxa de rede: ${fee} KSTD.`,
    register: "Registrar nó",
    confirm: "Confirmar",
    cancel: "Cancelar",
    sent: "Enviado. Vale quando estiver num bloco.",
    startsWhen: "Fica ativo num ponto de verificação diário quando o stake próprio tiver um dia.",
    verified: "✓ verificado na cadeia",
    reported: "segundo o seu nó",
    delegations: "Delegações recebidas",
    delegationsValue: (n: number, amount: string) =>
      `${n} stakes · ${amount} KSTD`,
    votes: "Votos incluídos nesta época",
    votesValue: (carried: number, seats: number) =>
      `${carried} de ${seats}`,
    earned: "Comissão ganha",
    earnedOutside: "Paga num endereço fora desta carteira",
    capacity: "Capacidade em relação ao limite",
    capacityValue: (claimed: string, cap: string) =>
      `${claimed} de ${cap} KSTD`,
    uptime: "Rodando há",
    hadPeer: "Com conexão",
    reachableLabel: "Acessível de fora",
    yes: "Sim",
    no: "Não",
    notKnown: "Ainda não se sabe",
    runningHere: "Nó rodando neste computador · mantenha o app aberto para continuar votando",
    notRunningHere: "Não está rodando neste computador agora: roda com o app aberto e a carteira desbloqueada, depois de registrado.",
    onServer: "Roda no seu servidor",
    serverSteps: "Configuração no servidor",
    status: (s: string) =>
      `${({ working: "Ativo", starting: "Iniciando", degraded: "Perdeu os votos na última época", "not working": "Não está funcionando", retiring: "Aposentando", staking: "Esperando o stake próprio", "key missing": "Chave ausente neste computador", "ready to register": "Pronto para registrar" } as Record<string, string>)[s] ?? s}`,
    changeCommission: "Mudar comissão",
    commissionNow: (p: string) =>
      `Comissão atual: ${p}%`,
    commissionPending: (p: string, block: number) =>
      `Muda para ${p}% a partir do bloco ${block}`,
    commissionRule: "Uma redução vale no próximo ponto de verificação diário. Um aumento espera pelo menos 7 (cerca de uma semana), para os delegadores poderem sair antes.",
    commissionFrom: (block: number) =>
      `Esta mudança vale a partir do bloco ${block}.`,
    retire: "Aposentar nó",
    retireNote: "Os stakes delegados voltam a votar pelas próprias carteiras no próximo ponto de verificação. Seu stake próprio fica bloqueado até você tirá-lo.",
  },
};
