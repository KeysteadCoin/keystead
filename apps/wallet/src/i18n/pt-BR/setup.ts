// Draft translation (pt-BR), not yet checked by a native speaker.
import type { Messages } from "../en";
// Strings for screens/Onboarding.tsx, Family.tsx, Inheritance.tsx.
import { plural } from "../plural";

export const setup: Messages["setup"] = {
  welcome: {
    title: "Bem-vindo ao Keystead",
    tagline: "Suas chaves, seu território.",
    intro:
      "Esta carteira guarda seu dinheiro no seu próprio computador. Ninguém mais o guarda, e ninguém mais pode perdê-lo.",
    create: "Criar uma nova carteira",
    haveWords: "Já tenho palavras de recuperação",
    withPeople: "Recuperar com a ajuda das minhas pessoas",
    duration: "Leva cerca de 3 minutos. Não precisa de conta, e-mail nem documento.",
    connectsLight: "Conecta no modo leve, pelos nós de outras pessoas.",
    connectsFull: "Conecta com o próprio nó completo neste computador (recomendado).",
    lightSaved: "O modo leve foi salvo e começa depois de reiniciar.",
    fullSaved: "O modo nó completo foi salvo e começa depois de reiniciar.",
    changeConnection: "Mudar como ele se conecta",
    testnetStillHere: "Sua carteira da testnet continua neste computador. Abra o Keystead (testnet) para usá-la.",
  },
  password: {
    choose: "Escolha uma senha",
    chooseHint: "Ela abre a carteira neste computador. Pelo menos 8 caracteres.",
    repeat: "Digite a senha de novo",
  },
  create: {
    title: "Criar uma nova carteira",
    forgetNote:
      "Se você esquecer esta senha, suas palavras de recuperação (próxima etapa) são o único jeito de entrar de novo.",
    creating: "Criando…",
    submit: "Criar carteira",
  },
  restore: {
    passwordTitle: "Escolha uma senha",
    wordsCorrect: "Suas palavras de recuperação estão corretas. Agora escolha uma senha para este computador.",
    // NATIVE REVIEW before mainnet (BTC review): bitcoinTakesTime.
    bitcoinTakesTime:
      "Se você usa Bitcoin nesta carteira, encontrar seus bitcoins pode levar algumas horas e baixar cerca de 12 GB. Enquanto isso, suas moedas estão seguras na rede Bitcoin, e o resto da carteira funciona normalmente.",
    restoring: "Restaurando…",
    submit: "Restaurar carteira",
    title: "Restaurar sua carteira",
    intro:
      "Digite suas palavras de recuperação na ordem, uma em cada campo. Você também pode colar todas de uma vez.",
    howMany: "Quantas palavras você tem?",
    wordCount: (n: number) => `${n} palavras`,
    wordsLabel: "Suas palavras de recuperação",
    wordN: (n: number) => `Palavra ${n}`,
    didNotFit: (n: number) =>
      plural("pt-BR", n, {
        one: `${n} palavra colada não coube. Uma frase de recuperação tem 12 ou 24 palavras.`,
        other: `${n} palavras coladas não couberam. Uma frase de recuperação tem 12 ou 24 palavras.`,
      }),
    continue: "Continuar",
    unknownWord: (n: number, word: string) =>
      `A palavra ${n} ("${word}") não é uma das palavras de recuperação. Confira a grafia.`,
  },
  unlock: {
    title: "Bem-vindo de volta",
    password: "Senha",
    opening: "Abrindo…",
    submit: "Abrir carteira",
  },
  backup: {
    noMatch: "Isso não confere. Verifique o que você anotou e tente de novo.",
    checkTitle: "Confira suas palavras de recuperação",
    checkIntro: "Digite estas palavras a partir da sua cópia em papel.",
    wordNumber: (n: number) => `Palavra número ${n}`,
    showAgain: "Mostrar as palavras de novo",
    check: "Conferir",
    title: "Anote suas palavras de recuperação",
    onlyWay: "Este é o único jeito de recuperar seu dinheiro se este computador quebrar.",
    howToKeep:
      "Escreva as palavras em papel, na ordem, e guarde o papel em um lugar seguro. Qualquer pessoa que as vir pode pegar seu dinheiro, então não tire foto delas nem as guarde na internet.",
    neverType:
      "Nunca digite estas palavras em um site nem as passe para ninguém, nem para alguém que diga ser do Keystead.",
    wordsLabel: "Palavras de recuperação",
    wroteAll: (n: number) => `Anotei todas as ${n} palavras em papel`,
    wroteAllUnknown: "Anotei todas as palavras em papel",
    continue: "Continuar",
  },
  preferences: {
    title: "Algumas escolhas",
    howMuch: "Quanto a carteira deve mostrar?",
    simple: "Simples (recomendado): só o que você precisa",
    advanced: "Avançado: também taxas, detalhes técnicos e registros",
    textSize: "Tamanho do texto",
    sizeNormal: "Normal",
    sizeLarge: "Grande",
    sizeLarger: "Maior",
    highContrast: "Alto contraste: texto mais escuro e bordas mais fortes",
    comingLater:
      "Em breve: mostrar valores na sua própria moeda. Para usar nós de outras pessoas em vez de rodar o software da rede aqui, escolha o modo leve em Configurações, em Conexão.",
    changeLater: "Você pode mudar isso depois em Configurações.",
    finish: "Concluir",
  },
  family: {
    splits: {
      twoOfThree: "3 pessoas, quaisquer 2 delas juntas (recomendado)",
      threeOfFive: "5 pessoas, quaisquer 3 delas juntas",
    },
    pieceEmpty: "Digite as palavras do papel, na ordem, com espaços entre elas.",
    pieceUnknownWord: (n: number) =>
      `A palavra ${n} não é uma das palavras das partes de recuperação. Confira a grafia.`,
    pieceWordCount: (n: number) => `${n} palavras (uma parte tem 20 ou 33).`,
    beforeYouStart: "Antes de começar, saiba disto:",
    anyCanTake: (n: number) =>
      `Quaisquer ${n} das suas pessoas, agindo juntas, podem pegar tudo, sem nenhum aviso.`,
    chooseWisely:
      "{warning} Escolha pessoas que não se juntariam contra você, de preferência pessoas que não se conhecem bem.",
    lostPiece: "Se alguém perder a própria parte, ela se foi. Você pode criar partes novas.",
    oldPiecesStillWork: (n: number) =>
      `Criar partes novas não cancela as antigas: quaisquer ${n} partes antigas continuam funcionando. Para excluir alguém de vez, mova seu dinheiro para uma nova carteira e crie partes para ela.`,
    replacingNote:
      "Suas partes antigas vão continuar funcionando depois disto. As partes novas só impedem que antigas e novas sejam misturadas.",
    howManyPeople: "Quantas pessoas?",
    personN: (n: number) => `Pessoa ${n}`,
    personHint: "Um primeiro nome, impresso na página da pessoa.",
    yourPassword: "Sua senha",
    passwordHint: "As partes são tão poderosas quanto suas palavras de recuperação.",
    folderNext:
      "Em seguida, você escolhe uma pasta. Uma página por pessoa é salva lá para você imprimir. As palavras nunca aparecem na tela.",
    folderWarning:
      "Juntas, as páginas são tão poderosas quanto suas palavras de recuperação. Escolha uma pasta que só você consiga abrir, de preferência um pen drive que você desconecta depois. Evite pastas que sincronizam com a internet (como OneDrive, Dropbox ou iCloud) e pastas que outras pessoas usam.",
    saving: "Salvando…",
    savePages: "Escolher uma pasta e salvar as páginas",
    practiceIntro: (n: number) =>
      `Peça a ${n} das suas pessoas que leiam a parte delas para você, e digite aqui. Nada é guardado e nenhum dinheiro é movido.`,
    pieceN: (n: number) => `Parte ${n}`,
    practiceOk: "✓ Estas partes reconstroem sua carteira.",
    practiceWrong:
      "✗ Estas partes não reconstroem esta carteira. Elas podem ser de outra carteira ou de um conjunto mais antigo.",
    done: "Concluído",
    checking: "Verificando…",
    check: "Conferir",
    deleted: (n: number) =>
      plural("pt-BR", n, {
        one: `${n} página apagada. Na maioria dos discos, apagar não é uma limpeza segura, então mantenha este computador protegido.`,
        other: `${n} páginas apagadas. Na maioria dos discos, apagar não é uma limpeza segura, então mantenha este computador protegido.`,
      }),
    title: "Recuperação em família",
    intro:
      "Se você perder suas palavras de recuperação, pessoas de confiança podem ajudar você a entrar de novo. Cada uma recebe uma parte impressa; nenhuma parte sozinha consegue fazer nada.",
    testOnly: "Só em redes de teste até este recurso passar por uma auditoria independente.",
    pagesSaved:
      "Páginas salvas. Imprima cada uma, entregue à pessoa certa e depois apague os arquivos daqui.",
    setUp: "Configurar a recuperação em família",
    anyOfPeople: (threshold: number, count: number) => `Quaisquer ${threshold} de ${count} pessoas`,
    madeOn: "{people}, criado em {date}.",
    holdersLabel: "Pessoas com uma parte",
    gaveTo: (name: string) => `Entreguei esta parte a ${name}`,
    notAllGiven: "Nem todas as partes foram entregues ainda.",
    stillSaved: "As páginas ainda estão salvas neste computador:",
    printThenDelete: "Imprima, entregue e depois apague.",
    deleteFiles: "Apagar os arquivos",
    practice: "Praticar a recuperação",
    makeNew: "Criar partes novas",
    recoveredTitle: "Suas palavras de recuperação",
    recoveredLead: "As partes das suas pessoas reconstruíram suas palavras de recuperação.",
    writeAgain:
      "Anote-as em papel de novo, na ordem, e guarde o papel em um lugar seguro. Qualquer pessoa que as vir pode pegar seu dinheiro.",
    wordsLabel: "Palavras de recuperação",
    wroteAll: (n: number) => `Anotei todas as ${n} palavras em papel`,
    continue: "Continuar",
    recoverTitle: "Recuperar com a ajuda das minhas pessoas",
    recoverIntro:
      "Peça às suas pessoas as partes delas, pessoalmente ou por telefone, e digite cada uma aqui. Você precisa de tantas quanto escolheu quando as criou (normalmente 2).",
    addPiece: "Adicionar outra parte",
    rebuilding: "Reconstruindo…",
    rebuild: "Reconstruir minhas palavras de recuperação",
  },
  inheritance: {
    wholeWait: "toda a espera",
    startSentence: (wait: string) =>
      `Este dinheiro vai para o seu plano de herança, continua sendo seu para gastar, e seu herdeiro pode pegar qualquer parte dele que ficar parada por ${wait}.`,
    unstakeSentence: (wait: string) =>
      `Isto faz o stake do dono parar de render e começa a desbloqueá-lo. Ele continua no plano, então o dono ainda pode pegá-lo de volta. Sua espera recomeça: você pode resgatá-lo quando ele ficar parado por ${wait}.`,
    sentences: {
      refresh:
        "Este dinheiro se move dentro do seu plano, então a espera do seu herdeiro recomeça para o dinheiro movido.",
      end: "Este dinheiro sai do plano para um endereço comum, e seu herdeiro não pode mais resgatá-lo.",
      leftovers: "Este dinheiro que ficou no endereço de um plano encerrado vai para um endereço comum seu.",
      claim: "Este dinheiro da herança vai para a sua carteira, onde só você pode gastá-lo.",
    },
    titles: {
      start: "Confira antes de começar o plano",
      refresh: "Confira antes de recomeçar a espera",
      end: "Confira antes de encerrar o plano",
      leftovers: "Confira antes de mover o que sobrou",
      claim: "Confira antes de resgatar",
      unstake: "Confira antes de retirar do staking",
    },
    buttons: {
      start: "Começar o plano",
      refresh: "Ainda estou aqui",
      end: "Encerrar o plano",
      leftovers: "Mover para fora",
      claim: "Resgatar agora",
      unstake: "Retirar do staking",
    },
    networkFee: "Taxa da rede: {amount}",
    highFee: "A taxa da rede é maior que um décimo do dinheiro que está sendo movido.",
    cancelsDropped:
      "Isto também usa dinheiro de um pagamento anterior que a rede descartou, então aquele nunca poderá ser concluído também.",
    goBack: "Voltar",
    working: "Processando…",
    sent: "Enviado para a rede. Conta quando estiver em um bloco, normalmente em um ou dois minutos.",
    reminderLabel: "Lembrete de herança",
    heirCanClaimNow: "Seu herdeiro já pode resgatar seu dinheiro.",
    heirCouldClaimIn: (when: string) => `Seu herdeiro poderia resgatar seu dinheiro em ${when}.`,
    lessThanADay: "menos de um dia",
    // Null only if the wallet has no figure; shown as it always was.
    aboutDays: (n: number | null) =>
      plural("pt-BR", n ?? 0, { one: `cerca de ${n ?? "?"} dia`, other: `cerca de ${n ?? "?"} dias` }),
    restartReminder:
      "{warning} Se você ainda está usando esta carteira, recomece a espera. Abrir o app não a recomeça sozinho.",
    coverageTitle: "Qual dinheiro o plano cobre",
    coverageLabel: "Cobertura",
    coverageKstdName: "KSTD:",
    coverageKstd:
      "{coin} coberto, incluindo o que você recebe e coloca em staking enquanto o plano está ativo. Stakes feitos antes dele não estão. Recompensas pagas a um endereço mais antigo (por exemplo, de mineração iniciada antes do plano) entram nele quando você aperta \"Ainda estou aqui\".",
    coverageSoonName: "Bitcoin, Litecoin, Dogecoin:",
    coverageSoon: "{coin} ainda não cobertos.",
    coverageNeverName: "Monero, Ethereum e outras:",
    coverageNever: "{coin} não cobertos.",
    beforeYouStart: "Antes de começar, saiba disto:",
    untouchedWarning:
      "Se o seu dinheiro ficar parado durante toda a espera, seu herdeiro pode pegar tudo, sem mais nenhum aviso.",
    onlyStillHere:
      "{warning} Só apertar \"Ainda estou aqui\" recomeça a espera para todo o seu dinheiro disponível para gastar. Um pagamento a recomeça só para o dinheiro que ele usa, e o dinheiro que você recebe começa a própria espera. Abrir o app não faz nada.",
    stakedDuring:
      "O dinheiro que você coloca em staking enquanto o plano está ativo é coberto, mas \"Ainda estou aqui\" não consegue recomeçar a espera dele: para recomeçar, retire do staking e coloque de novo. Se o seu herdeiro o retirar do staking, o dinheiro continua no plano e ele espera de novo.",
    stakedBefore:
      "O dinheiro que você já colocou em staking fica fora do plano. Para incluí-lo, retire do staking; quando ele for desbloqueado, \"Ainda estou aqui\" o coloca no plano.",
    letterNoSecret:
      "A carta que você imprime para seu herdeiro não contém nenhum segredo. Ela não consegue mover dinheiro, mas qualquer pessoa que a ler pode ver quanto há no plano.",
    heirCode: "O código do seu herdeiro",
    heirCodeHint:
      "Peça ao seu herdeiro para abrir a carteira Keystead dele, ir em Configurações, depois em Herança, e apertar \"Mostrar meu código de herdeiro\". É uma chave pública: não consegue mover dinheiro.",
    howLong: "Por quanto tempo seu dinheiro precisa ficar parado antes que seu herdeiro possa pegá-lo?",
    review: "Revisar",
    letterTitle: "Uma carta para seu herdeiro",
    letterIntro:
      "Uma página para imprimir e entregar ao seu herdeiro: passos simples e o código de que a carteira dele precisa. Não há palavras de recuperação, chaves nem senhas nela.",
    heirName: "O primeiro nome do seu herdeiro",
    heirNameHint: "Impresso no topo da carta.",
    letterSaved: (path: string) => `Carta salva: ${path}. Imprima e entregue ao seu herdeiro.`,
    saving: "Salvando…",
    saveLetter: "Escolher uma pasta e salvar a carta",
    copyFailed: "Não foi possível copiar. Selecione o código e copie manualmente.",
    heirTitle: "Se alguém indicar você como herdeiro",
    claimsLost:
      "Esta carteira esqueceu as heranças que estava esperando. Adicione cada uma de novo com o código da carta correspondente.",
    showHeirCode: "Mostrar meu código de herdeiro",
    yourHeirCode: "Seu código de herdeiro. Entregue à pessoa que está indicando você; ele não consegue mover dinheiro.",
    copied: "Copiado",
    copyCode: "Copiar o código",
    addInheritance: "Adicionar uma herança",
    addInheritanceHint:
      "Digite o código de resgate da carta que você recebeu. Procurar o dinheiro de um plano mais antigo pode levar vários minutos; enquanto isso, você pode usar o resto da carteira.",
    lookingForIt: "Procurando… isso pode levar vários minutos",
    add: "Adicionar",
    inheritancesLabel: "Heranças",
    waiting: "Aguardando: {amount}{claimable}{wait}",
    moreClaimableIn: (when: string) => ` · mais uma parte pode ser resgatada em ${when} se ficar parada`,
    firstClaimableIn: (when: string) => ` · a primeira parte pode ser resgatada em ${when} se ficar parada`,
    waitLabel: (label: string) => ` · espera de ${label}`,
    stakedByOwner:
      "Em staking pelo dono: {amount}. Não pode ser resgatado enquanto continuar em staking. Se for retirado do staking, continua no plano e a espera dele recomeça.",
    stakesReady: (n: number) =>
      plural("pt-BR", n, {
        one: "Um dos stakes do dono já esperou o bastante para você retirá-lo do staking.",
        other: `${n} dos stakes do dono já esperaram o bastante para você retirá-los do staking, um de cada vez.`,
      }),
    unstake: "Retirar do staking",
    readyToClaim:
      "Pronto para resgatar: {amount}. Até você resgatar, o dono ainda pode pegá-lo de volta.",
    claim: "Resgatar",
    title: "Herança",
    intro:
      "Indique alguém que possa pegar seu dinheiro se ele ficar parado por muito tempo. Até lá, só você pode movê-lo.",
    setUp: "Configurar um plano de herança",
    beingSetUp:
      "Seu plano está sendo configurado: aguardando a rede colocá-lo em um bloco. O dinheiro vai para ele a partir daí.",
    inThePlan: "No plano: {amount}",
    untouchedFor: "Qualquer parte que ficar parada por {wait} pode ser pega pelo seu herdeiro.{later}",
    claimSomeNow: " Seu herdeiro já pode resgatar uma parte.",
    firstTakenIn: (n: number) =>
      plural("pt-BR", n, {
        one: ` A primeira parte poderia ser pega em cerca de ${n} dia.`,
        other: ` A primeira parte poderia ser pega em cerca de ${n} dias.`,
      }),
    stakedInPlan:
      "Em staking no plano: {amount}. \"Ainda estou aqui\" não consegue recomeçar a espera dele{unstakeIn}. Para recomeçar, retire do staking e coloque de novo.",
    heirUnstakeIn: (n: number) =>
      plural("pt-BR", n, {
        one: `; seu herdeiro poderia retirá-lo do staking em cerca de ${n} dia`,
        other: `; seu herdeiro poderia retirá-lo do staking em cerca de ${n} dias`,
      }),
    outsidePlan:
      "Fora do plano: {amount} (por exemplo, uma recompensa que acabou de ficar disponível para gastar). \"Ainda estou aqui\" o coloca no plano.",
    maturingOutside:
      "Ainda amadurecendo ou sendo desbloqueado, fora do plano: {amount}. Quando ficar disponível para gastar, \"Ainda estou aqui\" o coloca no plano.",
    stakedOutside:
      "Em staking desde antes do plano começar, e não coberto: {amount}. Para incluí-lo, retire do staking; quando ele for desbloqueado, \"Ainda estou aqui\" o coloca no plano.",
    leftovers:
      "Ainda no endereço de um plano que você encerrou: {amount}. Seu herdeiro ainda poderia resgatá-lo depois da espera.",
  },
};
