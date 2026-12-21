// Draft translation (es), not yet checked by a native speaker.
import type { Messages } from "../en";
import { plural } from "../plural";

// Strings for screens/Settings.tsx.
export const settings: Messages["settings"] = {
  title: "Configuración",
  backToWallet: "Volver a la billetera",
  sectionsLabel: "Secciones de configuración",
  sections: {
    security: "Seguridad y recuperación",
    spending: "Seguridad de envíos",
    display: "Pantalla",
    notifications: "Notificaciones",
    chat: "Chat",
    connection: "Conexión",
    coins: "Monedas",
    about: "Acerca de y actualizaciones",
  },
  password: "Contraseña",
  saved: "Guardado.",
  save: "Guardar",
  cancel: "Cancelar",
  turnOnAdvanced: "Para verlos o cambiarlos, activa el Modo avanzado.",
  limits: {
    dollarsTitle: "Todas las monedas, en dólares",
    dollarsNote: "Se cuenta en todas las monedas que tienen precio, a la mediana de varios exchanges.",
    kstdTitle: "KSTD, hasta que tenga un precio de mercado",
    kstdNote: "Hasta que KSTD tenga un precio de mercado, los pagos en KSTD se cuentan aquí, en KSTD.",
    noLimit: "Sin límite",
    perDay: (amount: string) => `${amount} en cualquier periodo de 24 horas`,
    neverWait: "Nunca esperar",
    orMore: (amount: string) => `${amount} o más`,
    savedLater: (time: string) =>
      `Guardado. Lo que sea más estricto se aplica ya; la parte menos estricta entra en vigor el ${time}. Puedes cancelarla hasta entonces.`,
    savedPendingCancelled: "Guardado. Se aplica ya, y el cambio que estaba esperando se canceló.",
    savedNow: "Guardado. Se aplica ya.",
    cancelled: "Cancelado. Tu configuración queda como estaba.",
    sendingLimitLabel: "Límite de envío:",
    leftNow: (amount: string) => `${amount} disponibles ahora mismo`,
    largeWaitLabel: "Los pagos grandes a direcciones nuevas esperan 24 horas:",
    pending: (time: string, limit: string, large: string) =>
      `Esperando para entrar en vigor el ${time}: límite de envío ${limit}; pagos grandes ${large}.`,
    notYou: "Si tú no pediste esto, o alguien te dijo que lo hicieras, cancélalo.",
    cancelChange: "Cancelar este cambio",
    sendingLimit: "Límite de envío",
    recommended: (choice: string) => `${choice} (recomendado)`,
    countsAsLarge: "Pagos que cuentan como grandes",
    passwordHint: "Solo se necesita para hacer los ajustes menos estrictos.",
  },
  prices: {
    stopsOnUndo: (time: string) =>
      `Los precios dejarán de obtenerse el ${time}. Puedes volver a activarlos hasta entonces.`,
    fetchedAgain: "Los precios se vuelven a obtener.",
    title: "Precios",
    fetched: "Los precios se obtienen de varios exchanges cada pocos minutos.",
    notFetched: "No se están obteniendo precios.",
    offTakesTime:
      "Desactivar esto tarda 24 horas y necesita tu contraseña: protege tu límite diario.",
    stopsOn: (time: string) => `Los precios dejarán de obtenerse el ${time}.`,
    notYou: "Si tú no pediste esto, o alguien te dijo que lo hicieras, mantenlos activados.",
    keepFetching: "Seguir obteniendo precios",
    stop: "Dejar de obtener precios",
    fetchAgain: "Volver a obtener precios",
  },
  spending: {
    title: "Seguridad de envíos",
    intro:
      "Esto te protege si alguien te apura o te engaña para que envíes dinero. Hacerlos más estrictos funciona al instante. Hacerlos menos estrictos necesita tu contraseña y tarda 24 horas, para que nadie pueda convencerte por teléfono.",
    paused: "Los envíos están en pausa porque el registro de seguridad se restableció.",
    startsOn: (time: string) => `Vuelven a funcionar el ${time}.`,
    startsAfterSync: "Vuelven a funcionar 24 horas después de que la billetera se ponga al día con la red.",
  },
  display: {
    title: "Pantalla",
    advanced: "Modo avanzado: también comisiones, detalles técnicos y registros",
    textSize: "Tamaño del texto",
    highContrast: "Alto contraste",
    theme: "Tema",
    themeSystem: "Igual que esta computadora",
    themeLight: "Claro",
    themeDark: "Oscuro",
  },
  notifications: {
    title: "Notificaciones",
    intro:
      "La billetera las muestra por sí misma mientras está abierta. No interviene ningún servidor, así que nadie más se entera de cuándo te pagan.",
    received: "Dinero recibido",
    rewards: "Cada recompensa de minería o staking",
    amounts: "Mostrar montos en las notificaciones (pueden aparecer con la pantalla bloqueada)",
    chat: "Mensajes nuevos del chat (quién escribió, nunca lo que escribió)",
    security:
      "Seguridad: pagos programados listos, cambios en los ajustes de seguridad, envíos en pausa (siempre activado)",
  },
  chat: {
    title: "Chat",
    notSetUp: "El chat no está configurado en esta computadora. Abre la pestaña Chat para configurarlo.",
    nameSaved: "Nombre guardado.",
    nameLabel: "Tu nombre en el chat",
    nameHint: "Las personas con las que chateas lo ven.",
    saveName: "Guardar nombre",
    relays: "Retransmisores",
    relaysSaved: "Retransmisores guardados. Se les avisa del cambio a tus contactos.",
    saveRelays: "Guardar retransmisores",
    backupPending: "Tus contactos se guardan, cifrados, en tus retransmisores cuando el chat se haya sincronizado.",
    backedUpAt: (time: string) =>
      `La última copia de seguridad de tus contactos, cifrada, se guardó en tus retransmisores el ${time}.`,
  },
  connection: {
    title: "Conexión",
    offline: "Sin conexión ahora mismo · la billetera sigue intentando",
    connectedTo: (n: number) =>
      plural("es", n, { one: `Conectado a ${n} nodo`, other: `Conectado a ${n} nodos` }),
    syncing: (nodes: string) => `${nodes} · poniéndose al día`,
    stuck: (nodes: string) => `${nodes} · sin bloques nuevos desde hace un rato`,
    upToDate: (nodes: string) => `${nodes} · al día`,
    checking: "Verificando…",
    turnOnAdvanced: "Para ver o cambiar cómo se conecta, activa el Modo avanzado.",
    runningNow: "Funcionando ahora: {mode}.",
    light: "modo ligero, usando nodos de otras personas",
    full: "nodo completo en esta computadora",
  },
  security: {
    title: "Seguridad",
    neverAsks:
      "Keystead nunca te pide tus palabras de recuperación ni tu contraseña en un mensaje, un correo o una llamada.",
    checkup: "Revisión de las palabras de recuperación",
    lastChecked: (date: string) =>
      `Última revisión: ${date}. Hazla una vez al año para saber que tu copia en papel funciona.`,
    never: "nunca",
    checkWords: "Revisar mis palabras de recuperación",
    passwordIntro:
      "Asegúrate de que todavía tienes tus palabras de recuperación anotadas. Las palabras no se muestran; escribes algunas de ellas desde tu copia en papel.",
    yourPassword: "Tu contraseña",
    continue: "Continuar",
    wordNumber: (n: number) => `Palabra número ${n}`,
    check: "Revisar",
    noMatch: "Eso no coincide. Revisa tu copia en papel e inténtalo de nuevo.",
    passed: "Tus palabras de recuperación son correctas. Guarda el papel en un lugar seguro.",
  },
  passwordChange: {
    tooShort: "La nueva contraseña necesita al menos 8 caracteres.",
    differ: "Las dos contraseñas nuevas no son iguales.",
    title: "Cambiar tu contraseña",
    about:
      "La contraseña protege esta billetera en esta computadora. Cambiarla no cambia tus palabras de recuperación. Una nueva contraseña necesita al menos 8 caracteres.",
    change: "Cambiar contraseña",
    done: "Tu contraseña se cambió. Usa la nueva a partir de ahora.",
    current: "Contraseña actual",
    new: "Nueva contraseña",
    again: "La nueva contraseña otra vez",
  },
  bitcoin: {
    title: "Bitcoin",
    intro:
      "Guarda bitcoin en esta billetera con la misma frase de recuperación. Por ahora solo funciona en redes de prueba, mientras se revisa.",
    use: "Usar Bitcoin en esta billetera",
    offNeedsPassword:
      "Desactivar Bitcoin necesita tu contraseña, y espera hasta que termine cada intercambio.",
    keepOn: "Mantener Bitcoin activado",
    turnOff: "Desactivar Bitcoin",
    tray: "Seguir funcionando en la bandeja del sistema al cerrar la ventana",
    trayNote: "Mientras haya un intercambio abierto, la app siempre sigue funcionando en la bandeja del sistema, para poder terminarlo.",
  },
  litecoin: {
    title: "Litecoin",
    intro:
      "Guarda litecoin en esta billetera con la misma frase de recuperación. Por ahora solo funciona en redes de prueba, mientras se revisa.",
    use: "Usar Litecoin en esta billetera",
    offNeedsPassword:
      "Desactivar Litecoin necesita tu contraseña, y espera hasta que termine cada intercambio de Litecoin.",
    keepOn: "Mantener Litecoin activado",
    turnOff: "Desactivar Litecoin",
  },
  solana: {
    title: "Solana",
    intro:
      "Guarda SOL en esta billetera con la misma frase de recuperación (la misma dirección que muestra Phantom). Por ahora solo funciona en la red de prueba de Solana.",
    privacy:
      "Tu saldo se consulta a servidores de Solana operados por distintas empresas, y solo se muestra cuando dos de ellos coinciden. Mientras la app está abierta, ven tu dirección de SOL y tu dirección de internet (IP) cada 30 segundos aproximadamente. Es la misma dirección de SOL que muestra Phantom en la red principal de Solana, así que podrían vincular las dos.",
    use: "Usar SOL en esta billetera",
  },
  ethereum: {
    title: "Ethereum y USD Coin",
    intro:
      "Guarda ETH y USDC en esta billetera con la misma frase de recuperación (la misma dirección que muestra MetaMask). Por ahora solo funciona en la red de prueba de Ethereum (Sepolia).",
    privacy:
      "Tus saldos se consultan a servidores de Ethereum operados por distintas empresas (PublicNode, Tenderly y 1RPC), y solo se muestran cuando dos de ellos coinciden. Mientras la app está abierta, ven tu dirección de Ethereum y tu dirección de internet (IP) cada 30 segundos aproximadamente. Es la misma dirección que muestra MetaMask en la red principal de Ethereum, así que podrían vincular las dos.",
    usdcFreeze: "El emisor de USDC, Circle, puede congelar los USDC de cualquier dirección.",
    use: "Usar ETH y USDC en esta billetera",
  },
  monero: {
    chooseMonth: "Elige un mes y un año.",
    searchingAgain: "Buscando tus XMR otra vez desde entonces.",
    title: "Monero",
    intro:
      "Guarda XMR en esta billetera con la misma frase de recuperación (Cake Wallet encuentra el mismo dinero). Por ahora solo funciona en la red de prueba de Monero (stagenet).",
    nodes:
      "La billetera descarga bloques de Monero desde nodos públicos operados por cuatro personas distintas (monerodevs, Seth For Privacy, boldsuck y xmr-tw), los usa solo cuando dos coinciden, y encuentra tu dinero en esta computadora: tu clave privada de visualización nunca sale de ella. Los nodos ven tu dirección de internet (IP). Cuando pagas, ven con qué monedas se mezcla tu pago; en la red de prueba esto va por una conexión sin cifrar, que cualquiera en tu red podría observar.",
    use: "Usar XMR en esta billetera",
    scanFrom: (block: string) =>
      `Buscando tus XMR desde el bloque de Monero ${block}. Si falta dinero que tenías antes de eso, busca desde antes.`,
    searchFrom: "Buscar desde aproximadamente",
    searchEarlier: "Buscar desde antes",
    exportKeys: "Exportar claves de Monero…",
    ownNodeTitle: "Tu propio nodo de Monero",
    ownNodeHelp:
      "Si tienes tu propio nodo de Monero (monerod), escribe su dirección: https://, o http:// sin cifrar solo para un nodo en este ordenador. Entonces la billetera solo le pregunta a ese nodo y confía únicamente en sus respuestas; no se consulta a los nodos públicos. Por esa confianza, usar un nodo requiere tu contraseña y se aplica 24 horas después. Volver a los nodos públicos es inmediato.",
    ownNodeLabel: "Dirección del nodo",
    ownNodeSave: "Usar este nodo",
    ownNodeClear: "Usar los nodos públicos",
    ownNodeInUse: (url: string) => `Usando tu propio nodo: ${url}`,
    /** A node chosen, waiting out its 24 hours (XMR review #3). */
    ownNodeWaiting: (url: string, at: string) =>
      `Tu propio nodo ${url} se usará a partir del ${at}. Si no lo elegiste tú, cancélalo ahora.`,
    ownNodeCancel: "Cancelar este cambio",
  },
};
