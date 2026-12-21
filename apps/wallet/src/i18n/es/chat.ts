// Draft translation (es), not yet checked by a native speaker.
import type { Messages } from "../en";
import { plural } from "../plural";

// Strings for screens/Chat.tsx.
export const chat: Messages["chat"] = {
  title: "Chat",
  opening: "Abriendo el chat…",
  unavailable: "El chat no está disponible por ahora.",
  relaysExplained:
    "Los retransmisores son computadoras que guardan tus mensajes hasta que la app de la otra persona los recoge. No pueden leerlos. Pregúntale a quien opera tu nodo, o indica nodos de tu confianza, como host:puerto.",
  relayCount: (n: number) =>
    plural("es", n, {
      one: `Los mensajes pasan por ${n} retransmisor.`,
      other: `Los mensajes pasan por ${n} retransmisores.`,
    }),
  relayCountProject: (n: number) =>
    plural("es", n, {
      one: `Los mensajes pasan por ${n} retransmisor, operado por el proyecto Keystead.`,
      other: `Los mensajes pasan por ${n} retransmisores, operados por el proyecto Keystead.`,
    }),
  relayLabel: (n: number) => `Retransmisor ${n}`,
  relayLabelOptional: (n: number) => `Retransmisor ${n} (opcional)`,
  runByProject: "Operado por el proyecto Keystead",
  backToChats: "Volver a los chats",
  someone: "Alguien",
  you: "Tú",
  them: "esa persona",
  send: "Enviar",
  message: "Mensaje",
  messages: "Mensajes",
  noMessages: "Todavía no hay mensajes.",
  comingSoon: "Próximamente",
  newCount: (n: number) => plural("es", n, { one: `${n} nuevo`, other: `${n} nuevos` }),
  addSomeone: "Agregar a alguien",
  whoToAsk: "A quién preguntar",
  setUp: {
    title: "Configurar el chat",
    notHereYet: "Los chats de esta billetera todavía no están en esta computadora.",
    bringBackHeading: "Recuperar mis chats",
    bringBackIntro:
      "Tus contactos se guardan, cifrados, en los retransmisores que usaste antes. Indica al menos uno. Luego el chat vuelve a empezar con cada contacto por separado. Algunos pueden necesitar una nueva invitación; la lista muestra cuáles.",
    whatHappened: "Qué pasó",
    looking: "Buscando…",
    bringBack: "Recuperar mis chats",
    freshHeading: "O empieza de cero",
    freshWarning:
      "Empezarás sin contactos. Cualquier persona con la que chateaste antes necesitará una nueva invitación tuya.",
    freshRelays:
      "El nuevo chat usa los retransmisores indicados arriba, si hay alguno. La copia de seguridad de tu chat anterior ahí se reemplaza, para que nunca vuelva por error.",
    yesStartFresh: "Sí, empezar de cero",
    startFresh: "Empezar de cero",
  },
  otherChat: {
    text: "Empezaste un chat nuevo para esta billetera en otro dispositivo, así que este chat no tiene copia de seguridad en algunos de tus retransmisores. Si restauras tu billetera, recuperas el otro chat.",
    confirm:
      "El chat del otro dispositivo deja de tener copia de seguridad, y este es el que vuelve si restauras.",
    yesKeep: "Sí, conservar este chat",
    keepUsing: "Seguir usando este chat",
  },
  chooseRelays: {
    title: "Elige tus retransmisores de chat",
    save: "Guardar retransmisores",
  },
  chooseName: {
    label: "Tu nombre en el chat",
    hint: "Las personas que invites lo verán. Puedes cambiarlo en Configuración.",
    save: "Guardar nombre",
  },
  add: {
    copyFailed: "No se pudo copiar. Selecciona la invitación y cópiala a mano.",
    scanIntro: "Apunta la cámara a la invitación de chat en su pantalla, o usa una foto de ella.",
    already:
      "Ya chateas con {contact}. Usa esta nueva invitación solo si {name} te la envió en persona. Si no estás seguro, cancélala.",
    keepIt: (name: string) => `${name} la envió: conservarla`,
    cancelIt: "Cancelarla",
    done: "Listo. Aparecerá como “esperando respuesta” hasta que su app responda, lo que pasa la próxima vez que esté abierta. Ya puedes escribirle.",
    ok: "Aceptar",
    inviteHeading: "Invitar a alguien",
    inviteIntro:
      "Muéstrale este código, o envíale la invitación de otra forma. Cada invitación es para una sola persona.",
    inviteQr: "Código QR de tu invitación de chat",
    yourInvite: "Tu invitación",
    worksUntil: (time: string) => `Funciona hasta ${time}.`,
    copied: "Copiado",
    copyInvite: "Copiar invitación",
    makeAnother: "Crear otra",
    makeInvite: "Crear una invitación",
    useInviteHeading: "Usar una invitación que te dieron",
    pasteInvite: "Pega su invitación",
    connect: "Conectar",
    scanQr: "Escanear un código QR",
  },
  request: {
    youAskedFor: "Pediste {amount}",
    theyAskFor: "{name} pide {amount}",
    unreadableAmount: "dinero, pero no se puede leer el monto",
    toldPaid: (name: string) =>
      `Le dijiste a ${name} que pagaste esto. El Historial muestra si se realizó.`,
    pay: "Pagar",
    cantPay: "Esta solicitud no se puede pagar desde esta billetera.",
    youSaidPaid: "Dijiste que pagaste · transacción {transaction}",
    theySaidPaid: "{name} dice que pagó{transaction}. Revisa el Historial para ver si ya llegó.",
    paidTransaction: "· transacción {transaction}",
  },
  thread: {
    encrypted: "Cifrado de extremo a extremo",
    noAnswer: (name: string) =>
      `Todavía no hay respuesta de ${name}. Puede que su app ya no exista, o que haya cambiado desde tu copia de seguridad. En su lugar, uno de ustedes puede enviarle al otro una nueva invitación.`,
    stopWaitingNote:
      "Si dejas de esperar, lo que escribiste mientras tanto solo se envía si al final responde.",
    stopWaiting: "Dejar de esperar",
    reconnecting: (name: string) =>
      `Reconectando con ${name}. Esto pasa solo la próxima vez que su app esté abierta; los mensajes que escribas ahora se enviarán entonces.`,
    needsReconnect:
      "Para volver a hablar después de recuperar tus chats, uno de ustedes necesita una nueva invitación del otro.",
    waitingAnswer: "Esperando su respuesta. Los mensajes que escribas ahora se enviarán cuando su app responda.",
    pendingInvite: "Usaste una nueva invitación suya que todavía no ha respondido.",
    cancelThatInvite: "Cancelar esa invitación",
    checkSafety: "Verificar código de seguridad",
    safetyIntro:
      "Léanse este código en persona o en una llamada. Si coinciden, nadie está escuchando entre ustedes.",
    askForMoney: "Pedir dinero",
    askIntro: "Verá una solicitud para pagar a esta billetera, y puede elegir pagarla.",
    amountKstd: "Monto (KSTD)",
    whatFor: "Para qué es (opcional)",
    sendRequest: "Enviar solicitud",
  },
  group: {
    noOneToAdd:
      "Todavía no hay a quién agregar: solo las personas que respondieron tu invitación pueden estar en un grupo.",
    newTitle: "Nuevo grupo",
    newIntro:
      "Tú administras el grupo: tú eliges quién está en él. A cada persona que elijas se le pregunta, y se une cuando dice que sí. Hasta 32 personas.",
    name: "Nombre del grupo",
    create: "Crear grupo",
    inviteTo: (name: string) => `Invitar a ${name}`,
    aGroup: "un grupo",
    askedYouIn:
      "{admin} te invitó al grupo {group}. Todos en el grupo pueden leer lo que escribas ahí.",
    noName: "sin nombre",
    join: "Unirme",
    noThanks: "No, gracias",
    memberNotConnected: "Alguien (todavía sin conectar)",
    runsIt: "lo administra",
    notConnectedYet: "todavía sin conectar",
    removeConfirm: (name: string) => `¿Quitar a ${name}? Ya no recibirá nada más del grupo.`,
    yesRemove: "Sí, quitar",
    remove: "Quitar",
    fallbackTitle: "Grupo",
    theAdmin: "la persona que lo administra",
    itsAdmin: "Su administrador",
    waitingLetIn: (admin: string) =>
      `Esperando a que ${admin} te deje entrar. Esto pasa la próxima vez que su app esté abierta.`,
    removed: (admin: string) =>
      `Ya no estás en este grupo: ${admin} te quitó, o lo cerró. Lo que se escribió antes se queda aquí.`,
    left: "Saliste de este grupo. Lo que se escribió antes se queda aquí.",
    needsCheck:
      "Este grupo volvió desde tu copia de seguridad, que puede ser anterior a su último cambio. Revisa quién está en él antes de que alguien sepa de ti: quita a quien no debería estar y luego confirma.",
    everyoneListed: "Todos los de la lista deberían estar",
    waiting: (n: number) =>
      plural("es", n, {
        one: `${n} mensaje espera a alguien cuya app todavía no se ha conectado a la tuya. Se enviará cuando la suya esté abierta.`,
        other: `${n} mensajes esperan a alguien cuya app todavía no se ha conectado a la tuya. Se enviarán cuando la suya esté abierta.`,
      }),
    whoIsIn: (n: number) => `Quién está (${n})`,
    whoIsInAsked: (n: number, asked: number) => `Quién está (${n}, ${asked} invitados)`,
    youRunIt:
      "Tú administras este grupo. El código de seguridad de cada persona es el tuyo con el suyo: léanselo para estar seguros de quién es.",
    adminRunsIt: (admin: string) =>
      `${admin} administra este grupo y decide quién está. El código de seguridad de cada persona es el tuyo con el suyo: léanselo para estar seguros de quién es.`,
    members: "Miembros",
    askThem: "Invitarlos",
    addPeople: "Agregar personas",
    someoneGone: "Alguien que ya no está",
    writeHint: "Todos en el grupo pueden leer lo que escribas aquí.",
    closeConfirm: (title: string) =>
      `¿Cerrar ${title}? A todos en el grupo se les avisa que se cerró, y nadie podrá volver a escribir en él.`,
    leaveConfirm: (title: string, admin: string) =>
      `¿Salir de ${title}? Ya no recibirás sus mensajes. ${admin} puede volver a invitarte.`,
    yesClose: "Sí, cerrarlo",
    yesLeave: "Sí, salir",
    close: "Cerrar el grupo",
    leave: "Salir del grupo",
    stateCheck: "Revisa quién está",
    stateJoining: "Uniéndote…",
    stateRemoved: "Ya no estás",
    stateLeft: "Saliste",
  },
  contactState: {
    noAnswer: "Todavía sin respuesta",
    reconnecting: "Reconectando…",
    needsReconnect: "Necesita una nueva invitación",
    waiting: "Esperando respuesta",
  },
  list: {
    pickConversation: "Elige una conversación",
    onlyYou: "Solo tú y las personas con las que chateas pueden leer tus mensajes.",
    noOneYet: "Todavía no hay nadie. Usa Agregar a alguien para invitar a un amigo, o para usar una invitación que te envió.",
    problems: "Problemas del chat",
    conversations: "Conversaciones",
    newGroup: "+ Nuevo grupo",
    addSomeone: "+ Agregar a alguien",
    officialHeading: "Canales oficiales de Keystead",
    official: "Canales oficiales",
    groupInvites: "Invitaciones a grupos",
    groups: "Grupos",
    groupLine: (n: number) =>
      plural("es", n, { one: `${n} miembro · cifrado`, other: `${n} miembros · cifrado` }),
    direct: "Mensajes directos",
    noneYet: "Ninguno todavía.",
    people: "Personas",
    encrypted: "Cifrado",
    onlyYouAdd: "Solo las personas que agregues pueden enviarte mensajes directos.",
  },
  // The official channels' words, from the prototype (wallet-prototype.dc.html, Chat).
  channels: {
    dev: {
      name: "Desarrolladores de Keystead",
      sub: "Novedades del equipo",
      about:
        "Novedades del equipo, cada publicación firmada con una clave del equipo y verificada por esta app antes de mostrarse.",
    },
    general: {
      name: "Chat general",
      sub: "Conoce a otros usuarios de Keystead",
      about:
        "Una sala abierta para todos. Las personas pueden no ser quienes dicen: solo los miembros del equipo muestran una marca verificada.",
      placeholder: "Saluda a todos",
      warn: "Cualquiera puede publicar aquí. Las personas pueden no ser quienes dicen: solo los miembros del equipo muestran ✓. Nunca compartas tu frase de recuperación, y nunca envíes monedas a alguien que te escribe primero.",
    },
    ideas: {
      name: "Sugerencias",
      sub: "Ideas para Keystead, con votos",
      about:
        "Publica una idea para Keystead; otros pueden votar por ella. Los votos muestran interés, no un conteo de todos.",
      placeholder: "Sugiere una mejora",
      sendLabel: "Publicar",
    },
    requests: {
      name: "Solicitudes de nuevas monedas y tokens",
      sub: "Vota qué se agrega a Operar",
      about: "Pide que se agregue una moneda o token a Operar, y vota por las solicitudes de otros.",
      placeholder: "Solicita una moneda o token",
      sendLabel: "Solicitar",
    },
  },
  channel: {
    publicChannel: "Canal público · las publicaciones del equipo están firmadas y verificadas",
    neverFirst:
      "El equipo nunca te escribirá primero ni te pedirá tu frase de recuperación. Quien lo haga es un estafador.",
    noPosts: "Todavía no hay publicaciones.",
    posts: "Publicaciones",
    team: "Equipo de Keystead ✓",
    voteFor: (n: number) =>
      plural("es", n, { one: `Votar por esto (${n} voto)`, other: `Votar por esto (${n} votos)` }),
    onlyTeam:
      "Solo los miembros verificados del equipo de Keystead publican aquí. ¿Tienes una idea? Publícala en Sugerencias.",
  },
};
