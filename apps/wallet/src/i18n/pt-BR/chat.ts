// Draft translation (pt-BR), not yet checked by a native speaker.
import type { Messages } from "../en";
import { plural } from "../plural";

// Strings for screens/Chat.tsx.
export const chat: Messages["chat"] = {
  title: "Chat",
  opening: "Abrindo o chat…",
  unavailable: "O chat não está disponível no momento.",
  relaysExplained:
    "Relays são computadores que guardam suas mensagens até o app da outra pessoa buscá-las. Eles não conseguem lê-las. Pergunte a quem administra o seu nó, ou indique nós em que você confia, no formato host:porta.",
  relayCount: (n: number) =>
    plural("pt-BR", n, { one: `As mensagens passam por ${n} relay.`, other: `As mensagens passam por ${n} relays.` }),
  relayCountProject: (n: number) =>
    plural("pt-BR", n, {
      one: `As mensagens passam por ${n} relay, mantido pelo projeto Keystead.`,
      other: `As mensagens passam por ${n} relays, mantidos pelo projeto Keystead.`,
    }),
  relayLabel: (n: number) => `Relay ${n}`,
  relayLabelOptional: (n: number) => `Relay ${n} (opcional)`,
  runByProject: "Mantido pelo projeto Keystead",
  backToChats: "Voltar às conversas",
  someone: "Alguém",
  you: "Você",
  them: "a pessoa",
  send: "Enviar",
  message: "Mensagem",
  messages: "Mensagens",
  noMessages: "Nenhuma mensagem ainda.",
  comingSoon: "Em breve",
  newCount: (n: number) => plural("pt-BR", n, { one: `${n} nova`, other: `${n} novas` }),
  addSomeone: "Adicionar alguém",
  whoToAsk: "A quem perguntar",
  setUp: {
    title: "Configurar o chat",
    notHereYet: "As conversas desta carteira ainda não estão neste computador.",
    bringBackHeading: "Recuperar minhas conversas",
    bringBackIntro:
      "Seus contatos ficam guardados, criptografados, nos relays que você usou antes. Indique pelo menos um deles. Depois, o chat recomeça com cada contato separadamente. Alguns podem precisar de um novo convite; a lista mostra quais.",
    whatHappened: "O que aconteceu",
    looking: "Procurando…",
    bringBack: "Recuperar minhas conversas",
    freshHeading: "Ou começar do zero",
    freshWarning:
      "Você vai começar sem nenhum contato. Todos com quem você conversou antes vão precisar de um novo convite seu.",
    freshRelays:
      "O novo chat usa os relays indicados acima, se houver. O backup do seu chat antigo neles é substituído, para que ele nunca volte por engano.",
    yesStartFresh: "Sim, começar do zero",
    startFresh: "Começar do zero",
  },
  otherChat: {
    text: "Você começou um novo chat para esta carteira em outro dispositivo, então este chat não tem backup em alguns dos seus relays. Se você restaurar sua carteira, vai receber o outro chat de volta.",
    confirm:
      "O chat no outro dispositivo deixa de ter backup, e este é o que volta se você restaurar.",
    yesKeep: "Sim, manter este chat",
    keepUsing: "Continuar usando este chat",
  },
  chooseRelays: {
    title: "Escolha seus relays de chat",
    save: "Salvar relays",
  },
  chooseName: {
    label: "Seu nome no chat",
    hint: "As pessoas que você convidar veem este nome. Você pode mudá-lo em Configurações.",
    save: "Salvar nome",
  },
  add: {
    copyFailed: "Não foi possível copiar. Selecione o convite e copie manualmente.",
    scanIntro: "Aponte a câmera para o convite de chat na tela da pessoa, ou use uma foto dele.",
    already:
      "Você já conversa com {contact}. Use este novo convite só se {name} o enviou para você pessoalmente. Se não tiver certeza, cancele.",
    keepIt: (name: string) => `${name} enviou: manter`,
    cancelIt: "Cancelar",
    done: `Pronto. A pessoa vai aparecer como "esperando a pessoa" até o app dela responder, o que acontece na próxima vez que ele estiver aberto. Você já pode escrever para ela.`,
    ok: "OK",
    inviteHeading: "Convidar alguém",
    inviteIntro:
      "Mostre este código para a pessoa, ou envie o convite de outra forma. Cada convite é para uma pessoa.",
    inviteQr: "Código QR do seu convite de chat",
    yourInvite: "Seu convite",
    worksUntil: (time: string) => `Vale até ${time}.`,
    copied: "Copiado",
    copyInvite: "Copiar convite",
    makeAnother: "Criar outro",
    makeInvite: "Criar um convite",
    useInviteHeading: "Usar um convite que alguém deu a você",
    pasteInvite: "Cole o convite da pessoa",
    connect: "Conectar",
    scanQr: "Ler um código QR",
  },
  request: {
    youAskedFor: "Você pediu {amount}",
    theyAskFor: "{name} pede {amount}",
    unreadableAmount: "dinheiro, mas o valor não pode ser lido",
    toldPaid: (name: string) =>
      `Você avisou ${name} que pagou. O Histórico mostra se o pagamento foi concluído.`,
    pay: "Pagar",
    cantPay: "Este pedido não pode ser pago a partir desta carteira.",
    youSaidPaid: "Você disse que pagou · transação {transaction}",
    theySaidPaid: "{name} diz que pagou{transaction}. Confira o Histórico para ver se já chegou.",
    paidTransaction: "· transação {transaction}",
  },
  thread: {
    encrypted: "Criptografado de ponta a ponta",
    noAnswer: (name: string) =>
      `Nenhuma resposta de ${name} ainda. O app da pessoa pode ter sido removido, ou mudado desde o seu backup. Em vez disso, um de vocês pode enviar um novo convite ao outro.`,
    stopWaitingNote:
      "Se você parar de esperar, o que escreveu nesse meio-tempo só será enviado se a pessoa acabar respondendo.",
    stopWaiting: "Parar de esperar",
    reconnecting: (name: string) =>
      `Reconectando com ${name}. Isso acontece sozinho na próxima vez que o app da pessoa estiver aberto; as mensagens que você escrever agora serão enviadas nessa hora.`,
    needsReconnect:
      "Para conversarem de novo depois de recuperar suas conversas, um de vocês precisa de um novo convite do outro.",
    waitingAnswer: "Esperando a pessoa responder. As mensagens que você escrever agora serão enviadas quando o app dela responder.",
    pendingInvite: "Você usou um novo convite da pessoa que ela ainda não respondeu.",
    cancelThatInvite: "Cancelar esse convite",
    checkSafety: "Conferir código de segurança",
    safetyIntro:
      "Leiam este código um para o outro pessoalmente ou em uma ligação. Se os de vocês forem iguais, ninguém está escutando entre vocês.",
    askForMoney: "Pedir dinheiro",
    askIntro: "A pessoa vai ver um pedido para pagar esta carteira, e pode escolher pagar.",
    amountKstd: "Valor (KSTD)",
    whatFor: "Para que é (opcional)",
    sendRequest: "Enviar pedido",
  },
  group: {
    noOneToAdd:
      "Ainda não há ninguém para adicionar: só pessoas que responderam ao seu convite podem estar em um grupo.",
    newTitle: "Novo grupo",
    newIntro:
      "Você administra o grupo: você escolhe quem está nele. Cada pessoa que você escolher recebe um convite e entra quando aceitar. Até 32 pessoas.",
    name: "Nome do grupo",
    create: "Criar grupo",
    inviteTo: (name: string) => `Convidar para ${name}`,
    aGroup: "um grupo",
    askedYouIn:
      "{admin} convidou você para o grupo {group}. Todos nele podem ler o que você escrever lá.",
    noName: "sem nome",
    join: "Entrar",
    noThanks: "Não, obrigado",
    memberNotConnected: "Alguém (ainda não conectado)",
    runsIt: "administra",
    notConnectedYet: "ainda não conectado",
    removeConfirm: (name: string) => `Remover ${name}? A pessoa não vai receber mais nada do grupo.`,
    yesRemove: "Sim, remover",
    remove: "Remover",
    fallbackTitle: "Grupo",
    theAdmin: "a pessoa que administra",
    itsAdmin: "O administrador",
    waitingLetIn: (admin: string) =>
      `Esperando ${admin} deixar você entrar. Isso acontece na próxima vez que o app da pessoa estiver aberto.`,
    removed: (admin: string) =>
      `Você não está mais neste grupo: ${admin} removeu você ou encerrou o grupo. O que foi escrito antes continua aqui.`,
    left: "Você saiu deste grupo. O que foi escrito antes continua aqui.",
    needsCheck:
      "Este grupo voltou do seu backup, que pode ser mais antigo que a última mudança dele. Confira quem está nele antes que alguém receba mensagens suas: remova quem não deveria estar lá e depois confirme.",
    everyoneListed: "Todos da lista devem estar no grupo",
    waiting: (n: number) =>
      plural("pt-BR", n, {
        one: `${n} mensagem espera por alguém cujo app ainda não se conectou ao seu. Ela será enviada quando o app dessa pessoa estiver aberto.`,
        other: `${n} mensagens esperam por alguém cujo app ainda não se conectou ao seu. Elas serão enviadas quando o app dessa pessoa estiver aberto.`,
      }),
    whoIsIn: (n: number) => `Quem está nele (${n})`,
    whoIsInAsked: (n: number, asked: number) => `Quem está nele (${n}, ${asked} convidados)`,
    youRunIt:
      "Você administra este grupo. O código de segurança de cada pessoa é o seu junto com o dela: leiam um para o outro para ter certeza de quem ela é.",
    adminRunsIt: (admin: string) =>
      `${admin} administra este grupo e define quem está nele. O código de segurança de cada pessoa é o seu junto com o dela: leiam um para o outro para ter certeza de quem ela é.`,
    members: "Membros",
    askThem: "Convidar",
    addPeople: "Adicionar pessoas",
    someoneGone: "Alguém que não está mais no grupo",
    writeHint: "Todos no grupo podem ler o que você escrever aqui.",
    closeConfirm: (title: string) =>
      `Encerrar ${title}? Todos nele serão avisados de que foi encerrado, e ninguém poderá escrever nele de novo.`,
    leaveConfirm: (title: string, admin: string) =>
      `Sair de ${title}? Você não vai mais receber as mensagens dele. ${admin} pode convidar você de volta.`,
    yesClose: "Sim, encerrar",
    yesLeave: "Sim, sair",
    close: "Encerrar o grupo",
    leave: "Sair do grupo",
    stateCheck: "Conferir quem está nele",
    stateJoining: "Entrando…",
    stateRemoved: "Não está mais no grupo",
    stateLeft: "Saiu",
  },
  contactState: {
    noAnswer: "Sem resposta ainda",
    reconnecting: "Reconectando…",
    needsReconnect: "Precisa de um novo convite",
    waiting: "Esperando a pessoa",
  },
  list: {
    pickConversation: "Escolha uma conversa",
    onlyYou: "Só você e as pessoas com quem você conversa podem ler suas mensagens.",
    noOneYet: "Ninguém ainda. Use Adicionar alguém para convidar um amigo, ou para usar um convite que ele enviou para você.",
    problems: "Problemas no chat",
    conversations: "Conversas",
    newGroup: "+ Novo grupo",
    addSomeone: "+ Adicionar alguém",
    officialHeading: "Canais oficiais do Keystead",
    official: "Canais oficiais",
    groupInvites: "Convites de grupo",
    groups: "Grupos",
    groupLine: (n: number) => `${n} no grupo · criptografado`,
    direct: "Mensagens diretas",
    noneYet: "Nenhuma ainda.",
    people: "Pessoas",
    encrypted: "Criptografado",
    onlyYouAdd: "Só as pessoas que você adicionar podem mandar mensagens diretas para você.",
  },
  // The official channels' words, from the prototype (wallet-prototype.dc.html, Chat).
  channels: {
    dev: {
      name: "Desenvolvedores do Keystead",
      sub: "Novidades da equipe",
      about:
        "Novidades da equipe, cada post assinado por uma chave da equipe e verificado por este app antes de ser mostrado.",
    },
    general: {
      name: "Chat geral",
      sub: "Conheça outros usuários do Keystead",
      about:
        "Uma sala aberta para todos. As pessoas podem não ser quem dizem ser: só membros da equipe aparecem com a marca de verificado.",
      placeholder: "Diga olá para todos",
      warn: "Qualquer pessoa pode postar aqui. As pessoas podem não ser quem dizem ser: só membros da equipe aparecem com ✓. Nunca compartilhe sua frase de recuperação, e nunca envie moedas para alguém que mandou mensagem para você primeiro.",
    },
    ideas: {
      name: "Sugestões",
      sub: "Ideias para o Keystead, com votos",
      about:
        "Poste uma ideia para o Keystead; outras pessoas podem votar nela. Os votos mostram interesse, não a opinião de todos.",
      placeholder: "Sugira uma melhoria",
      sendLabel: "Postar",
    },
    requests: {
      name: "Pedidos de novas moedas e tokens",
      sub: "Vote no que será adicionado a Negociar",
      about: "Peça que uma moeda ou token seja adicionado a Negociar, e vote nos pedidos de outras pessoas.",
      placeholder: "Peça uma moeda ou token",
      sendLabel: "Pedir",
    },
  },
  channel: {
    publicChannel: "Canal público · os posts da equipe são assinados e verificados",
    neverFirst:
      "A equipe nunca vai mandar mensagem para você primeiro nem pedir sua frase de recuperação. Quem fizer isso é golpista.",
    noPosts: "Nenhum post ainda.",
    posts: "Posts",
    team: "Equipe Keystead ✓",
    voteFor: (n: number) =>
      plural("pt-BR", n, { one: `Votar nisto (${n} voto)`, other: `Votar nisto (${n} votos)` }),
    onlyTeam:
      "Só membros verificados da equipe Keystead postam aqui. Tem uma ideia? Poste em Sugestões.",
  },
};
