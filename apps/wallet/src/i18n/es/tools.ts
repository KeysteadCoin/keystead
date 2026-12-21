// Draft translation (es), not yet checked by a native speaker.
import type { Messages } from "../en";
// Strings for screens/Node.tsx, Updates.tsx, Details.tsx, Connection.tsx, AddressBook.tsx, SendChoices.tsx, SignMessage.tsx, ScanQr.tsx, RawTransaction.tsx, Notices.tsx.
import { plural } from "../plural";

export const tools: Messages["tools"] = {
  node: {
    copyLogFailed: "No se pudo copiar. Selecciona el registro y cópialo a mano.",
    keyTrusted: "{address}: su nueva clave es de confianza; se vuelve a usar desde la próxima sincronización.",
    keyChanged:
      "{address} muestra una clave distinta a la de antes, así que no se usa. Alguien podría estar entre tú y ese nodo. Si quien lo opera te dice que su clave cambió, compárala con la que te lea y luego confía en ella.",
    keyShowsNow: "La clave que muestra ahora:",
    keyShowsNowLabel: (address: string) => `Clave que muestra ahora ${address}`,
    trustNewKey: "Confiar en su nueva clave",
    /** What the user types to approve a deep reorganisation. */
    approveWords: "seguir la otra rama",
    approved: (height: number) =>
      `Aprobado. La billetera sigue la otra rama en la próxima sincronización, si todavía llega al bloque ${height}.`,
    approveOtherBranch: "Aprobar la otra rama",
    splitAlert: (forkHeight: number, tipHeight: number, reason: string) =>
      `La red se dividió en el bloque ${forkHeight}. Otra rama, que ahora llega al bloque ${tipHeight}, tiene más trabajo de minería detrás, pero ${reason}. Eso es más de lo que esta app sigue sin preguntarte.`,
    reasonTooDeep: (blocks: number) =>
      `seguirla desharía los últimos ${blocks} bloques que sigue esta billetera`,
    reasonTooFar: (blocks: number) =>
      `llega ${blocks} bloques más allá de la división, demasiado lejos para que esta app verifique las participaciones creadas en ella`,
    attackerWarning:
      "Un atacante que controle tus nodos podría mostrarte una rama así. Apruébala solo si sabes que la red realmente se pasó a ella, por ejemplo por los anuncios del proyecto Keystead o por tu propio nodo completo. Si no estás seguro, no la apruebes: actualiza la app, o cambia al modo de nodo completo.",
    splitAt: (hash: string) => `División en: ${hash}`,
    otherBranchAt: (hash: string) => `La otra rama ahora en: ${hash}`,
    approveHint:
      "El bloque de la división sigue igual; el bloque más nuevo de la otra rama cambia a medida que crece. Aprobar cubre esa rama hasta el bloque mostrado.",
    typeToApprove: "Para aprobar, escribe {words}",
    approve: "Aprobar",
    typeTheWords: "Escribe las palabras para aprobar.",
    checkedHere: "Verificado aquí",
    whatThisAppChecks: "Qué verifica esta app",
    checksVerified: "El trabajo de minería y los votos de los stakers, en cada bloque que sigue la billetera",
    checksWorkOnly: (from: number | null) =>
      `El trabajo de minería y los votos de los stakers, pero desde el bloque ${from} los bloques cuentan como respaldados solo por minería: la app estuvo cerrada mucho tiempo, así que esos stakers podrían haber vendido sus claves desde entonces, y muy pocos nodos en redes distintas coincidieron. Una actualización de la app cubre esos bloques.`,
    checkingStartedAt: "La verificación empezó en",
    firstBlock: "El primer bloque",
    startedFrom: (block: number | null) =>
      `El bloque ${block}, el punto de control que trae esta versión de la app`,
    otherBranches: "Otras ramas",
    noHeavierBranch: "Ninguna con más trabajo de minería",
    heavierPending: (height: number | null) =>
      `Una rama más pesada está esperando verificaciones (hasta el bloque ${height}). Mientras tanto, la billetera se queda en la rama que verificó.`,
    needsApproval: "Una división profunda está esperando tu aprobación (abajo).",
    updateNeeded: "Se necesita actualizar",
    upgradeFrom: (block: number) =>
      `Desde el bloque ${block}, el registro de los stakers no coincide con lo que calcula esta versión, con todas las pruebas presentes. Es posible que la red use una regla que esta versión no conoce. La billetera se queda en el último bloque que pudo verificar.`,
    appVersion: "Versión de la app",
    checkpointOutdated:
      "Su punto de control tiene más de 90 días. Actualiza la app para que tu saldo siga verificado.",
    heading: "Nodo",
    network: "Red",
    mode: "Modo",
    modeLight:
      "Ligero: encabezados, filtros de bloque y votos de los stakers desde tus nodos, verificados aquí",
    modeFull: "Nodo completo: cada bloque se descarga y se verifica en esta computadora",
    ownKey: "La clave de este nodo",
    bestBlock: "Mejor bloque",
    bestBlockAt: (height: number, time: string) => `${height}, a las ${time}`,
    bestBlockHash: "Hash del mejor bloque",
    walletCheckedUpTo: "Billetera verificada hasta",
    walletHeight: (height: number) => `el bloque ${height}`,
    waitingTransactions: "Transacciones esperando un bloque (según este nodo)",
    maybeCancelled: "Bloques que los stakers podrían haber cancelado",
    none: "Ninguno",
    uncertainBlocks: (n: number) =>
      `${n}: anteriores al punto de control de esta app, así que se decidió según lo que dijo la mayoría de tus nodos, sin verificarse aquí`,
    paymentsOnTheirWay: "Pagos en camino",
    queueIncomplete:
      "La lista de pagos en espera de un nodo llegó incompleta, así que un pago para ti podría no aparecer hasta que esté en un bloque.",
    lastSyncWithNews: "Última sincronización con novedades",
    lastSync: (time: string, height: number, checked: number, downloaded: number, undone: number) =>
      `${time}: hasta el bloque ${height}, se verificaron ${checked} filtros de bloque, se descargaron ${downloaded} bloques${undone > 0 ? `, se deshicieron ${undone} en una reorganización` : ""}`,
    nothingNew: "Nada nuevo desde que se abrió la billetera.",
    lastSyncProblem: "Último problema de sincronización",
    nodesInUseCount: (n: number) => `Nodos en uso (${n})`,
    peersCount: (n: number) => `Pares (${n})`,
    bannedNodes: "Apartados por una hora tras enviar datos que no pasaron la verificación: {nodes}",
    encryptionLight:
      "Cada conexión con tus nodos está cifrada. Cada nodo demuestra una clave: su identidad, que se mantiene de un inicio al siguiente. Si quien lo opera te lee una clave distinta, alguien podría estar en medio.",
    encryptionFull:
      "Cada conexión con otros nodos está cifrada. Un nodo al que nos conectamos demuestra su clave: su identidad, que se mantiene de un inicio al siguiente. Si quien lo opera te lee una clave distinta, alguien podría estar en medio. La clave de un nodo o billetera que se conectó a nosotros no es una identidad: Keystead crea una nueva cada vez.",
    notConnected: "No conectado a ningún otro nodo.",
    nodesInUse: "Nodos en uso",
    address: "Dirección",
    direction: "Dirección de la conexión",
    theirBlock: "Su bloque al conectarse",
    key: "Clave",
    clientPeer: "Una billetera ligera o app de chat conectada a nosotros",
    inboundPeer: "Se conectaron a nosotros",
    outboundPeer: "Nos conectamos a ellos",
    chatRelays: "Retransmisores de chat",
    relayKeysIntro:
      "La clave que demostró cada uno de tus retransmisores de chat la primera vez que se vio. El chat lee un retransmisor solo mientras muestra la misma. Pídele a quien lo opera que te lea la suya (un nodo de Keystead la muestra al iniciar); si no coinciden, quita el retransmisor.",
    relayKeys: "Claves de los retransmisores de chat",
    notSeenYet: "Todavía no visto",
    log: "Registro",
    logIntro:
      "Lo que ha hecho la app desde que se abrió la billetera, lo más nuevo primero: los últimos 500 eventos, guardados solo en memoria y borrados al bloquear la billetera. No incluye direcciones, montos, ID de transacciones, contraseñas ni palabras de recuperación, ni nada que apunte a tu dinero en la blockchain. Sí muestra cuándo pasaron las cosas, así que compártelo solo con alguien de confianza, por ejemplo en un reporte de error que envíes tú mismo.",
    copied: "Copiado",
    copyLog: "Copiar el registro",
    nothingLogged: "Todavía no hay nada registrado.",
    logLines: "Líneas del registro",
    console: "Consola",
    consoleNeedsFull:
      "La consola lee del propio nodo de esta computadora, así que requiere el modo de nodo completo. Puedes cambiarlo en Configuración, en Conexión.",
    consoleIntro:
      "Lee del propio nodo de esta computadora, por ejemplo {info} o {block} seguido de un hash de bloque. No puede enviar, minar ni cambiar nada: los pagos se hacen en Enviar dinero. Nada de lo que escribas aquí se guarda.",
    command: "Comando",
    running: "Ejecutando…",
    run: "Ejecutar",
    consoleOutput: "Salida de la consola",
  },
  updates: {
    networkNames: {
      mainnet: "red principal",
      testnet: "red de prueba",
      regtest: "red de prueba local",
    },
    notChecked: "Todavía no se ha buscado.",
    checkedJustNow: "Buscado hace un momento.",
    checkedMinutesAgo: (minutes: number) => `Buscado hace ${minutes} min.`,
    checkedHoursAgo: (hours: number) => `Buscado hace ${hours} h.`,
    checkedOn: (date: string) => `Buscado el ${date}.`,
    checkingBuild: "Verificando esta compilación…",
    notSwitchedOn: "Las actualizaciones todavía no están activadas en esta compilación.",
    ready: (version: string) =>
      `La versión ${version} está lista. Firmada por el equipo de Keystead · firma verificada ✓`,
    checkingForNew: "Buscando una nueva versión…",
    upToDate: (checked: string) => `Al día. ${checked}`,
    heading: "Actualizaciones",
    updateNow: "Actualizar ahora",
    notSwitchedOnTitle: "Las actualizaciones no están activadas en esta compilación",
    checking: "Buscando…",
    checkNow: "Buscar ahora",
    whatsNew: (version: string) => `Novedades de ${version}`,
    confirmTitle: (version: string) => `¿Actualizar a Keystead ${version}?`,
    updating: "Actualizando…",
    updateAndRestart: "Actualizar y reiniciar",
    notNow: "Ahora no",
    autoCheck: "Buscar actualizaciones automáticamente",
    backgroundNote:
      "Las nuevas versiones se descargan en segundo plano y se verifica su firma. No se instala nada hasta que presiones Actualizar ahora.",
    onlyFromApp:
      "Las actualizaciones solo llegan desde dentro de esta app y siempre están firmadas por el equipo de Keystead. Nunca instales una actualización de Keystead desde un enlace que alguien te envíe.",
    updateKeystead: "Actualiza Keystead.",
    fromTeam: "Del equipo de Keystead.",
    dismissLabel: "Descartar este mensaje",
    dismiss: "Descartar",
    criticalKicker: "Mensaje importante del equipo de Keystead",
    pleaseUpdate: "Por favor, actualiza Keystead",
    remindLater: "Recordármelo más tarde",
    criticalFine:
      "Este mensaje está firmado por el equipo de Keystead y fue verificado por esta app. El equipo nunca te pide tus palabras de recuperación ni tu contraseña.",
  },
  details: {
    sent: (amount: string) => `Enviaste ${amount}`,
    movedToSelfUnknown: "Moviste dinero a otra de tus propias direcciones",
    movedToSelf: (amount: string) => `Moviste ${amount} a otra de tus propias direcciones`,
    mined: (amount: string) => `Ganaste ${amount} con minería`,
    stakingReward: (amount: string) => `Ganaste ${amount} por los votos de tus participaciones`,
    staked: (amount: string) => `Pusiste ${amount} en staking`,
    unstaked: (amount: string) => `Retiraste ${amount} del staking`,
    onItsWay: (amount: string) => `${amount} va en camino hacia ti`,
    received: (amount: string) => `Recibiste ${amount}`,
    waitingForConfirmation: "Esperando confirmación",
    confirmingReceived: "Confirmando, aprox. un minuto. No puedes gastarlo hasta que se confirme.",
    confirming: "Confirmando, aprox. un minuto.",
    confirmed: "Confirmado",
    final: "Definitivo",
    inBlock: (block: number | null) => `En el bloque ${block}.`,
    cantBeReversedSuffix: " No se puede revertir.",
    // Blocks come about a minute apart.
    finalIn: (n: number) =>
      plural("es", n, {
        one: "Definitivo en aprox. un minuto: a partir de entonces no se puede revertir.",
        other: `Definitivo en aprox. ${n} minutos: a partir de entonces no se puede revertir.`,
      }),
    possiblyCancelled: "Posiblemente cancelado",
    possiblyCancelledText:
      "Los stakers podrían haber votado para cancelar este bloque. Es más antiguo que el punto desde donde esta versión de la app empieza a verificar, así que se guio por lo que dijo la mayoría de tus nodos. No lo consideres definitivo; el modo de nodo completo lo verifica por sí mismo.",
    notSpendableYet: "Aún no se puede gastar",
    spendableIn: (n: number) =>
      plural("es", n, {
        one: `Se podrá gastar en aprox. ${n} minuto (falta ${n} bloque).`,
        other: `Se podrá gastar en aprox. ${n} minutos (faltan ${n} bloques).`,
      }),
    unstakedUnlock:
      "Las monedas retiradas del staking se desbloquean aproximadamente un día después. Ganar, en la barra lateral, muestra exactamente cuándo.",
    copyFailed: "No se pudo copiar. Selecciona el ID y cópialo a mano.",
    didNotGoThrough: "Este pago no se realizó",
    noLongerShowing: "Ya no se muestra",
    loading: "Cargando…",
    receivedGone:
      "Este pago ya no va en camino. Quien lo envió podría haberlo cancelado o reemplazado. No ha salido nada de tu billetera.",
    ownPaymentDropped:
      "La red lo descartó antes de que llegara a un bloque, y el dinero vuelve a aparecer en tu billetera. Hasta que hagas otro pago, todavía podría realizarse si alguien en la red lo reenvía. Tu próximo pago usa parte del mismo dinero, así que solo uno de los dos podrá realizarse, y puedes volver a enviar con seguridad.",
    notInHistory: "Esta transacción no está en el historial de tu billetera.",
    toSelfPending:
      "Está esperando un bloque otra vez, así que cuánto fue a esa dirección y cuánto volvió como cambio se muestra cuando se confirme. Solo la comisión de red salió de tu billetera.",
    onlyFeeLeft: "Solo la comisión de red salió de tu billetera.",
    when: "Cuándo",
    to: "Para",
    recipientAddress: "Dirección de destino",
    recipientNotRecorded:
      "No registrado en esta computadora. La billetera guarda a quién pagaste solo para los pagos enviados desde esta computadora.",
    paidToYourAddress: "Pagado a tu dirección",
    networkFee: "Comisión de red",
    totalLeft: "Total que salió de tu billetera",
    confirmations: "Confirmaciones",
    transactionId: "ID de la transacción",
    copied: "Copiado",
    copyId: "Copiar ID",
  },
  connection: {
    /**
     * Said wherever light mode can be chosen (ADR 0034, "The limit of a light
     * wallet", as changed by header-v4 §4.6: the votes are checked here now).
     */
    lightWarning:
      "El modo ligero usa nodos de otras personas. Verifica por sí mismo el trabajo de minería y los votos " +
      "de los stakers, pero no puede ver todo lo que ve un nodo completo. Si todos los nodos que usas los opera el " +
      "mismo atacante, o si alguien con mucha potencia de minería y claves antiguas de stakers mantiene una cadena " +
      "secreta durante más de aproximadamente un día, podría mostrarte pagos que el resto de la red " +
      "rechaza. Guarda los montos grandes en el modo de nodo completo. La minería y el staking nuevo también requieren el " +
      "modo de nodo completo.",
    /** The honest limit of the check after time away (header-v4 §4.5, "Staleness"). */
    lightAwayNote:
      "Después de que la app ha estado cerrada más de unas 9½ horas, considera los votos de los stakers " +
      "verificados solo si al menos 4 nodos en redes distintas coinciden en los bloques más nuevos. Eso " +
      "hace más difícil que un solo atacante la engañe, pero no prueba nada. Si coinciden muy " +
      "pocos, la app considera esos bloques respaldados solo por minería hasta que una actualización de la app los cubra. " +
      "Agrega al menos 4 nodos en redes distintas para evitarlo.",
    /** Said when light mode's list is the built-in seed nodes (ADR 0083). */
    seedsNote:
      "Estos son los nodos iniciales de Keystead, operados por el proyecto Keystead. Agrega también nodos operados por otras " +
      "personas, para no depender de un solo operador.",
    /** Said beside the switch that makes this computer findable (ADR 0084). */
    acceptNote:
      "Así, otros nodos pueden conectarse a esta computadora y darles su dirección de internet a nodos nuevos, " +
      "lo que ayuda a que la red crezca. Tu dirección se vuelve pública. Activado a menos que lo desactives.",
    upnpNote:
      "Si tu router lo permite, la app le pide que abra un puerto, para que nodos fuera de tu casa puedan " +
      "llegar a este. Desactívalo para configurar tu router tú mismo.",
    legend: "Cómo se conecta esta app",
    full: "Nodo completo en esta computadora (recomendado): verifica cada bloque por sí mismo",
    light: "Modo ligero: arranca rápido y usa poco espacio en disco, usando nodos de otras personas",
    nodesToUse: "Nodos a usar",
    nodesToConnect: "Nodos a los que conectarse (opcional)",
    nodesHint: "Uno por línea, como 192.0.2.7:39333.",
    helpNetwork: "Ayuda a la red: deja que otros nodos se conecten a esta computadora",
    openPort: "Abrir un puerto en mi router automáticamente (UPnP)",
    countStats: "Contar este nodo en las estadísticas de la red de Keystead",
    reachTitle: "Otros nodos no pueden llegar a este equipo",
    reachBody:
      "La billetera funciona con normalidad y se conecta a otros nodos. Pero los nodos de fuera no pueden conectarse a ella, así que este equipo no ayuda a los nodos nuevos a encontrar la red y no puede funcionar como nodo de ayuda. Suele impedirlo el Firewall de Windows o el router.",
    firewallAllow: "Permitir Keystead en el Firewall de Windows",
    firewallAllowNote: (port: number) =>
      `Windows pide permiso una vez. La regla solo deja entrar a Keystead, por el puerto ${port}, y solo en redes privadas.`,
    firewallDone: "Keystead está permitido en el Firewall de Windows en redes privadas.",
    privateHow:
      "Windows suele marcar la red de casa como pública, y ahí la regla no se aplica. En una red de confianza, como la de casa, márcala como privada: Configuración, Red e Internet, tu conexión Wi-Fi o Ethernet, Tipo de perfil de red, Privada.",
    routerHow: (port: number) =>
      `Tu router: redirige el puerto TCP ${port} a este equipo (suele estar en Reenvío de puertos o Servidor virtual) o activa UPnP.`,
    manualHow:
      "¿Prefieres hacerlo a mano? Seguridad de Windows, Firewall y protección de red, Permitir una aplicación a través del firewall, Cambiar la configuración: marca Privada junto a Keystead (usa Permitir otra aplicación si no aparece).",
    otherSystemsHow: (port: number) =>
      `Para arreglarlo, permite las conexiones TCP entrantes en el puerto ${port} en el firewall de este equipo y redirige ese puerto a este equipo en tu router (o activa UPnP allí).`,
    countStatsNote:
      "Una vez al día este equipo se conecta a uno de los servidores semilla de Keystead para avisar de que está en línea, con un ID aleatorio para ese día y la versión que ejecuta. El servidor ve la dirección de internet de este equipo en ese momento, registra solo su país y no guarda ninguna dirección; nada vincula un día con el siguiente. Así cuenta los nodos la página Red. Si lo desactivas, la visita diaria también se detiene.",
    oneNode:
      "Con un solo nodo no se muestran los totales del pool ni la tasa de staking. Agrega un segundo nodo para verlos.",
    save: "Guardar la configuración de conexión",
    restarting: "Reiniciando…",
    restartNow: "Reiniciar ahora",
    saved: "Guardado.",
    lightAfterRestart: "El modo ligero empieza después de reiniciar.",
    fullAfterRestart: "El modo de nodo completo empieza después de reiniciar.",
    nodeListAfterRestart: "La lista de nodos se usa después de reiniciar.",
    lockedFirstSuffix: " Primero se bloquea tu billetera; tu dinero no se ve afectado.",
    saveFirst: "Primero guarda tus cambios: al reiniciar se usa lo que esté guardado.",
  },
  addressBook: {
    whoAreYouPaying: "¿A quién le vas a pagar?",
    done: "Listo",
    editAddressBook: "Editar la libreta de direcciones",
    remove: (name: string) => `Quitar a ${name}`,
    someoneNew: "+ Alguien nuevo",
    saveToAddressBook: "Guardar en la libreta de direcciones",
    theirName: "Su nombre",
    namePlaceholder: "Ponle un nombre, como Mamá o Ahorros",
    labelFor: (address: string) => `Etiqueta para ${address}`,
    labelPlaceholder: "Etiqueta, como Renta o Minería",
    saveLabel: "Guardar etiqueta",
    myAddresses: "Mis direcciones",
    noLabel: "Sin etiqueta",
    shownNow: "Mostrada ahora",
    paid: "Pagada",
    notPaidYet: "Todavía sin pagos",
    showAddress: "Mostrar esta dirección",
    changeLabel: "Cambiar etiqueta",
    addLabel: "Agregar una etiqueta",
    labelForNew: "Etiqueta para una dirección nueva",
    newAddress: "Nueva dirección",
    privacyNote:
      "Usar una dirección nueva para cada persona mantiene tu historial más privado. Todas las direcciones vienen de tu única frase de recuperación, y las etiquetas se quedan en esta computadora.",
  },
  sendChoices: {
    customRateError: (max: number) =>
      `Escribe un número entero de unidades base por byte, de 1 a ${max}.`,
    legend: "Comisión y monedas (Avanzado)",
    networkFee: "Comisión de red",
    low: "Baja",
    lowHint:
      "1 unidad base por byte, el mínimo de la red. Cuando la red está ocupada, el pago puede esperar, o ser descartado y no enviarse; en ese caso el dinero vuelve a tu billetera.",
    normal: "Normal",
    normalHint: "2 unidades base por byte. Lo que usa el Modo simple.",
    high: "Alta",
    highHint: "5 unidades base por byte. Pasa antes que las comisiones más bajas cuando los bloques están llenos.",
    custom: "Personalizada",
    customHint: (max: number) => `Tu propia tasa, de 1 a ${max} unidades base por byte.`,
    feeRate: "Tasa de comisión (unidades base por byte)",
    chooseCoins: "Elegir qué monedas gastar",
    chooseCoinsHint: "Si no, la billetera elige la menor cantidad de monedas necesarias.",
    yourCoins: "Tus monedas",
    privacyNote:
      "Gastar varias monedas juntas le muestra a cualquiera que mire la blockchain que pertenecen a la misma persona. Se gastan todas las monedas que marques; lo que sobre vuelve a ti como cambio.",
    loadingCoins: "Cargando tus monedas…",
    noCoins: "Todavía no tienes monedas.",
    confirmations: (n: number) =>
      plural("es", n, { one: `${n} confirmación`, other: `${n} confirmaciones` }),
    maturing: (blocks: number) =>
      plural("es", blocks, {
        one: `Recompensa de minería, se podrá gastar en ${blocks} bloque más`,
        other: `Recompensa de minería, se podrá gastar en ${blocks} bloques más`,
      }),
    unlocking: (blocks: number) =>
      plural("es", blocks, {
        one: `Retirado del staking, se podrá gastar en ${blocks} bloque más`,
        other: `Retirado del staking, se podrá gastar en ${blocks} bloques más`,
      }),
    coinsChosen: (n: number) =>
      plural("es", n, {
        one: `${n} moneda elegida: {total}, antes de la comisión.`,
        other: `${n} monedas elegidas: {total}, antes de la comisión.`,
      }),
  },
  signMessage: {
    copyFailed: "No se pudo copiar. Selecciona la firma y cópiala a mano.",
    signWarning:
      "Firma solo palabras que escribiste tú y que entiendes. Una firma no puede mover dinero, pero puede usarse para afirmar que aceptaste algo.",
    signWith: "Firmar con esta dirección tuya",
    message: "Mensaje",
    messageHint: (count: number) =>
      `Hasta 1,000 caracteres (${count} hasta ahora). Se firma exactamente como está escrito.`,
    approveNote:
      "Luego tu computadora te pide, en una ventana propia, que apruebes estas palabras exactas. No se firma nada hasta que lo apruebes ahí.",
    sign: "Firmar",
    signature: "Firma",
    signatureHint: "Envía esto junto con el mensaje y tu dirección.",
    copied: "Copiado",
    copySignature: "Copiar firma",
    theirAddress: "Su dirección",
    theMessage: "El mensaje",
    theMessageHint:
      "Exactamente como lo envió: cada espacio y cada línea cuentan. Los saltos de línea se leen como saltos de línea simples (LF).",
    theSignature: "La firma",
    check: "Verificar",
    valid:
      "✓ Válida. Este mensaje fue firmado por quien controla esta dirección. Pero cualquiera puede reenviar una firma: para comprobar que la persona con la que hablas es dueña de la dirección, pídele que firme una frase que elijas tú.",
    notValid:
      "✗ No es válida. La firma no coincide con este mensaje y esta dirección. No confíes en ella.",
    heading: "Firmar o verificar un mensaje",
    intro: "Demuestra que eres dueño de una dirección sin mover dinero, o verifica la prueba de otra persona.",
    signOrVerify: "Firmar o verificar",
    signWithMine: "Firmar con mi dirección",
    verifyOther: "Verificar a otra persona",
  },
  scanQr: {
    paymentIntro:
      "Apunta la cámara a una dirección o solicitud de pago, o usa una foto de ella. Igual revisarás todo antes de que se envíe nada.",
    cameraNotAllowed:
      "No se permitió el acceso a la cámara. Puedes permitirlo en la configuración de tu sistema, o usar una foto en su lugar.",
    cameraFailed: "No se pudo iniciar la cámara. Puedes usar una foto en su lugar.",
    noCodeFound:
      "No se encontró ningún código QR en esa foto. Prueba con una foto más de cerca, o recórtala para dejar solo el código.",
    heading: "Escanear un código QR",
    startingCamera: "Iniciando la cámara…",
    useCamera: "Usar la cámara",
    cameraOn: "Cámara encendida",
    cameraView: "Vista de la cámara",
    choosePicture: "Elegir una foto",
    pasteHint: "O pega una captura de pantalla aquí (Ctrl+V).",
    close: "Cerrar",
  },
  rawTransaction: {
    kinds: {
      pay: "Pago",
      stake: "Participación en staking",
      unbonding: "Retirado del staking, desbloqueándose",
      data: "Datos (sin moneda)",
      extension: "Reservado para una mejora futura",
    },
    notOnNode:
      "El nodo de esta computadora no tiene esta transacción ahora mismo. Si se acaba de confirmar, inténtalo de nuevo en un momento.",
    copied: "Copiado.",
    copyFailed: "No se pudo copiar. Selecciona el texto y cópialo a mano.",
    saved: "Guardado.",
    label: "Transacción en bruto",
    hide: "Ocultar la transacción en bruto",
    show: "Mostrar la transacción en bruto",
    summary: (size: number, version: number, lockTime: number) =>
      `${size} bytes · versión ${version} · tiempo de bloqueo ${lockTime}`,
    coinbaseSuffix: " · una recompensa de bloque: no gasta monedas",
    spends: "Gasta",
    inputs: "Entradas",
    yourCoin: (amount: string | null) => `Tu moneda, ${amount} KSTD`,
    notYourCoin: "No es tu moneda",
    pays: "Paga",
    outputs: "Salidas",
    yoursSuffix: " · tuya",
    rewardsTo: "Recompensas para {address}",
    hex: "Hex",
    copyHex: "Copiar hex",
    saveFile: "Guardar como archivo",
  },
  notices: {
    neverAsks:
      "Keystead nunca envía una notificación pidiendo tus palabras de recuperación o tu contraseña. Si ves una, es una estafa.",
    heading: "Notificaciones",
    backToWallet: "Volver a la billetera",
    empty: "No hay notificaciones desde que abriste la billetera.",
    security: "Seguridad",
    isNew: "(nueva)",
    openSettings: "Abrir Configuración",
    openChat: "Abrir el chat",
    listScope:
      "Esta lista cubre el tiempo que la billetera ha estado abierta, y se borra cuando la bloqueas.",
  },
};
