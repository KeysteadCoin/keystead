// Draft translation (es), not yet checked by a native speaker.
import type { Messages } from "../en";
// Strings for screens/Stake.tsx, Mine.tsx, MineAsic.tsx.
import { plural } from "../plural";

export const earn: Messages["earn"] = {
  comingSoon: "Próximamente",
  stake: {
    aboutAMinute: "aprox. un minuto",
    aboutMinutes: (n: number) =>
      plural("es", n, { one: `aprox. ${n} minuto`, other: `aprox. ${n} minutos` }),
    aboutHours: (n: number) =>
      plural("es", n, { one: `aprox. ${n} hora`, other: `aprox. ${n} horas` }),
    aboutDays: (n: number) => plural("es", n, { one: `aprox. ${n} día`, other: `aprox. ${n} días` }),
    startText: (startBlock: string, wait: string, minStakes: number, lockBy: string, age: string) =>
      `Las recompensas de staking empiezan en el bloque ${startBlock}, dentro de ${wait}, cuando cuenten al menos ${minStakes} participaciones. Ya puedes hacer staking: las participaciones confirmadas hasta el bloque ${lockBy} (${age} antes) tienen la antigüedad suficiente para ganar desde el inicio.`,
    finalityOn: "Esta computadora también firma los votos de finalidad de tu participación, que vuelven definitivos los bloques.",
    finalityWatching: (wait: string) =>
      `Verificando que ninguna otra computadora firme con tu clave de staking antes de que esta empiece (${wait}). Si otra computadora con tus palabras de recuperación firma, esta se detiene sola. Dos que empiecen en el mismo momento todavía podrían firmar las dos, así que firma solo en una computadora.`,
    finalityConfirmingGroups: (groups: number) =>
      `Antes de firmar, esta billetera espera a que computadoras en 4 redes distintas confirmen la cadena (${groups} hasta ahora).`,
    finalityConfirming: (groups: number, seeds: number) =>
      `Antes de firmar, esta billetera espera a que computadoras en 4 redes distintas confirmen la cadena (${groups} hasta ahora), o a que lo hagan 2 servidores semilla de Keystead (${seeds} hasta ahora).`,
    finalityNoSeeds: (groups: number) =>
      `Esta billetera todavía no firma. Antes de firmar, computadoras en 4 redes distintas, o 2 servidores semilla de Keystead, deben confirmar la cadena. Hasta ahora la confirman ${groups}, y no se puede llegar a ningún servidor semilla. Empezará sola cuando llegue a ellos. Revisa tu conexión a internet.`,
    finalityConflict:
      "Esta billetera no firma: una computadora a la que se conecta muestra otra versión de la cadena. Espera hasta que ninguna lo haga y vuelve a comprobar antes de firmar.",
    finalityWatchingLong: (wait: string) =>
      `Es la primera vez que firma en esta computadora, así que comprueba durante más tiempo que ninguna otra computadora firme con tu clave de staking (${wait}). Si otra computadora con tus palabras de recuperación firma, esta se detiene sola. Firma solo en una computadora.`,
    finalityStopped:
      "La firma de finalidad se detuvo: tu clave de staking firmó un voto en otra computadora. Solo una computadora puede firmar a la vez, o tu participación puede ser quemada. Primero deja de firmar en la otra computadora y luego firma en esta.",
    finalityOff:
      "Esta computadora no firma los votos de finalidad de tu participación (los votos que vuelven definitivos los bloques). Exactamente una computadora debe firmar por tu participación: elige esta solo si ninguna otra computadora con tus palabras de recuperación lo hace.",
    staked: "En staking",
    unlockingStarted: "Desbloqueo iniciado",
    stakedDone: (amount: string) =>
      `${amount} KSTD se están bloqueando. Aparecerán en staking cuando la red lo confirme, normalmente en uno o dos minutos.`,
    unlockingDone: (amount: string, wait: string) =>
      `${amount} KSTD se están desbloqueando. Podrás gastarlos en ${wait}.`,
    done: "Listo",
    checkStake: "Revisa antes de hacer staking",
    checkUnstake: "Revisa antes de retirar del staking",
    stakeConfirm: (fee: string, wait: string) =>
      `Estás bloqueando {amount} en staking, con una comisión de red de ${fee} KSTD. Las monedas siguen siendo tuyas, pero no puedes gastarlas mientras estén en staking. Para recuperarlas, las retiras del staking, y el desbloqueo tarda ${wait}.`,
    unstakeConfirm: (fee: string, wait: string) =>
      `Estás desbloqueando esta participación. Después de la comisión de red de ${fee} KSTD, {amount} se podrán gastar en ${wait}. Hasta entonces no se pueden gastar ni volver a poner en staking.`,
    goBack: "Volver",
    approveInWindow: "Apruébalo en la ventana que se abrió…",
    stakeNow: "Hacer staking ahora",
    unstakeNow: "Retirar del staking ahora",
    notVerified: " (mostrado por nodos, sin verificar)",
    needsFullNode:
      "El staking requiere el modo de nodo completo. Las monedas en staking ganan votando sobre bloques nuevos, y en modo ligero esta app no puede verificar los bloques sobre los que votaría. Puedes cambiarlo en Configuración, en Conexión. Las monedas que ya pusiste en staking siguen siendo tuyas, y todavía puedes desbloquearlas.",
    howMuch: "¿Cuánto quieres poner en staking?",
    intro: (wait: string) =>
      `El staking bloquea parte de tus monedas para ayudar a mantener segura la red Keystead. Las monedas bloqueadas se quedan en tu billetera y siguen siendo tuyas. Puedes desbloquearlas cuando quieras; el desbloqueo tarda ${wait}.`,
    aboutADay: "aprox. un día",
    rewardsOff:
      "Las recompensas de staking todavía no están activadas en esta versión. Puedes poner y retirar del staking para probarlo, pero por ahora las monedas en staking no ganan nada.",
    rateUnavailable:
      "La tasa de staking actual no está disponible por ahora. Tus participaciones cobran cada vez que uno de sus votos entra en un bloque, así que mantén la app abierta.",
    paysOnceVoting:
      "El staking paga cuando empiece la votación en esta red. Hasta entonces, las monedas en staking no ganan nada.",
    paysAbout: (apr: string, unverified: string) =>
      `El staking paga aprox. ${apr}% al año ahora mismo${unverified}. La tasa baja cuando más personas hacen staking y sube cuando lo hacen menos. Tus participaciones cobran cada vez que uno de sus votos entra en un bloque, así que mantén la app abierta.`,
    amountLabel: "Cuánto poner en staking (KSTD)",
    amountHint: (min: string, max: string) =>
      `Al menos ${min} KSTD. Puedes poner hasta ${max} KSTD, menos una pequeña comisión de red.`,
    nameLabel: "Ponle nombre a tu participación (opcional)",
    nameHint: "Para que recuerdes para qué es, como Vacaciones. Solo en esta computadora.",
    review: "Revisar",
    stakeFallbackName: "Participación",
    rename: "Cambiar nombre",
    nameIt: "Ponerle nombre",
    stakeName: "Nombre de la participación",
    saveName: "Guardar nombre",
    amount: "Monto",
    perYear: "Estimado por año",
    perYearAbout: (amount: string) => `aprox. ${amount} KSTD`,
    nothingYet: "Nada todavía",
    earnsBy: "Gana mediante",
    thisComputer: "Esta computadora",
    howItEarns: "Cómo gana",
    whileOpen: "Mientras la app está abierta",
    whileOpenText: "Esta computadora vota por la participación. Mantén la app abierta para ganar.",
    helperNode: "Nodo de ayuda",
    helperNodeText:
      "Una computadora siempre encendida que tú eliges vota por ti, a cambio de una pequeña comisión. Tus monedas nunca salen de tu billetera.",
    stakeMore: "Poner más en staking: crear una participación nueva",
    stakeDetailsLabel: "Detalles de la participación",
    stakeDetails: (id: string, lockedAt: number, countsFrom: number) =>
      `${id} · bloqueada en el bloque ${lockedAt} · cuenta desde el bloque ${countsFrom}`,
    unstakeNote: (wait: string) =>
      `Al retirar del staking deja de ganar de inmediato. Las monedas se podrán gastar en ${wait}.`,
    unstake: "Retirar del staking",
    title: "Gana con staking",
    moreWaysLabel: "Más formas de ganar:",
    moreWays: "{label} pon monedas en un pool y gana comisiones de intercambio",
    atAGlance: "Tu staking de un vistazo",
    stakedFigure: "En staking",
    available: "Disponible para staking",
    currentRate: "Tasa actual",
    rateAYear: (apr: string) => `${apr}% al año`,
    notPayingYet: "Todavía no paga",
    changesWithStake: (unverified: string) => `Cambia según cuánto hay en staking${unverified}`,
    startsWithVoting: "Empieza cuando empiece la votación",
    earnedSoFar: "Ganado hasta ahora",
    rewardsEarned: "Recompensas de staking ganadas",
    yourStakedCoins: "Tus monedas en staking",
    yourStakes: "Tus participaciones",
    lightNoVotes:
      "En modo ligero tus participaciones no votan, así que no ganan nada. Para ganar, cambia al modo de nodo completo en Configuración, en Conexión. Tus monedas en staking siguen siendo tuyas de cualquier forma.",
    votingUnknown: "Por ahora no se sabe si la votación ya empezó.",
    votingOn: (n: number) =>
      plural("es", n, {
        one: `La votación está activa. Tus participaciones votaron ${n} vez desde que abriste la billetera. Mantén la app abierta: tus participaciones solo pueden votar mientras está funcionando.`,
        other: `La votación está activa. Tus participaciones votaron ${n} veces desde que abriste la billetera. Mantén la app abierta: tus participaciones solo pueden votar mientras está funcionando.`,
      }),
    votingNotStarted: (minStakes: number) =>
      `La votación todavía no empezó en esta red. Empieza cuando al menos ${minStakes} participaciones tengan la antigüedad suficiente para contar.`,
    nothingStaked: "Nada en staking.",
    startsCountingIn: (wait: string) => `Empieza a contar en ${wait}`,
    counting: "Contando",
    newStake: "+ Nueva participación",
    splitNote: "Divide tus monedas en participaciones para distintos objetivos. Cada una gana por separado.",
    unlocking: "Desbloqueándose",
    nothingUnlocking: "Nada desbloqueándose.",
    spendableIn: (wait: string) => `Se podrá gastar en ${wait}`,
    yourHelperNode: "Tu nodo de ayuda {soon}",
    helperNodeIntro:
      "¿Tienes una computadora siempre encendida? Ejecuta un nodo de ayuda para que otras personas ganen a través de ti, y gana una comisión sobre sus recompensas.",
    laterVersion: "Disponible en una versión posterior",
    runHelperNode: "+ Ejecutar un nodo de ayuda",
    pickHelper: "Elige un nodo de ayuda",
    noHelpers: "Aún no hay nodos de ayuda registrados en la red.",
    feeChip: (pct: string) => `${pct}% de comisión`,
    founderRun: "Del fundador",
    carried: (carried: number, seats: number) => `${carried} de ${seats} votos incluidos en esta época`,
    noSeatsYet: "Aún no le tocan votos en esta época",
    helperStatus: {
      working: "Funcionando",
      starting: "Empieza en el próximo punto de control diario",
      degraded: "Perdió sus votos: por ahora no cobra comisión",
      "not working": "No funciona",
      retiring: "Retirándose",
    },
    helperFull: "Lleno",
    feeLineHelper: (pct: string) =>
      `Comisiones: 1% de la red (fondo de desarrollo y fondo de liquidez) más ${pct}% del nodo de ayuda, solo sobre las recompensas.`,
    feeLineOpen: "Comisiones: 1% de la red (fondo de desarrollo y fondo de liquidez), solo sobre las recompensas. Mantén la app abierta para ganar.",
    movesTo: (name: string, wait: string) => `Pasa a ${name} en ${wait}, en el próximo punto de control diario.`,
    comesBack: (wait: string) => `Vuelve a este ordenador en ${wait}, en el próximo punto de control diario.`,
    notDelegable: "Los votos de esta participación los firma otra clave, así que su nodo de ayuda no se puede cambiar aquí.",
    checkDelegate: "Ceder los votos a un nodo de ayuda",
    checkRevoke: "Recuperar los votos",
    delegateConfirm: (name: string, pct: string, fee: string, wait: string) =>
      `{amount} se queda en tu billetera y solo tú puedes retirarlo. ${name} firma sus votos de bloque y se queda con el ${pct}% de la recompensa de cada voto. Empieza en ${wait}. Comisión de red: ${fee} KSTD.`,
    revokeConfirm: (fee: string, wait: string) =>
      `{amount} vuelve a votar desde este ordenador en ${wait}. Mantén la app abierta para ganar. Comisión de red: ${fee} KSTD.`,
    delegateNow: "Ceder los votos",
    revokeNow: "Recuperar",
    commissionLabel: "Comisión",
    votesCarriedLabel: "Votos incluidos · época",
    selfStakeLabel: "Participación propia",
    capacityLabel: "Capacidad (hacia el límite)",
    nearlyFull: (pct: number) => `${pct}%: casi lleno`,
    verifiedTitle: "Verificado en la cadena",
    verifiedNote:
      "Todas las cifras se verifican en la cadena (✓). La capacidad muestra cuánto le falta a un nodo de ayuda para llegar al límite: uno casi lleno no puede recibir mucho más.",
    chosenHelper: "Elegido",
    delegateTo: (name: string) => `Delegar en ${name}`,
    rowHelper: "Nodo de ayuda",
    rowCommission: (pct: string) => `${pct}% de la recompensa de cada voto`,
    rowTakesEffect: "Empieza",
    rowIn: (wait: string) => `en ${wait}`,
    noPasswordNote: "No hace falta contraseña: no mueve monedas, solo decide quién firma tus votos.",
    burnedLabel: "Participación quemada",
    burned: "Se quemaron {amount} de tu participación y no se pueden recuperar.",
    burnedWhy:
      "Tu clave de staking firmó dos votos que se contradicen. Eso pasa cuando las mismas palabras de recuperación firman en dos computadoras a la vez, así que deja que solo una computadora haga staking.",
    finalitySigning: "Firma de finalidad",
    signingOn: "Firma de finalidad: activada.",
    signingOff: "Firma de finalidad: desactivada.",
    signingStarting: (detail: string) => `Firma de finalidad: iniciando. ${detail}`,
    changeInAdvanced: "Para cambiarlo, activa el Modo avanzado.",
    stopSigning: "Dejar de firmar en esta computadora",
    signHere: "Firmar en esta computadora",
    movingSigning:
      "Para mover la firma a otra computadora: primero deja de firmar aquí, luego guarda el historial de firmas de esta computadora, y cárgalo en la otra computadora antes de firmar ahí.",
    historySaved: "Historial de firmas guardado.",
    historyLoaded: (votes: number, epoch: number) =>
      plural("es", votes, {
        one: `Se cargó ${votes} voto de finalidad, hasta la época ${epoch}.`,
        other: `Se cargaron ${votes} votos de finalidad, hasta la época ${epoch}.`,
      }),
    saveHistory: "Guardar historial de firmas",
    loadHistory: "Cargar historial de firmas",
    signingHistory: "Historial de firmas",
    breakdown: "Desglose del staking",
    networkStake: "Participación que vota en toda la red: {value}{note}",
    notAvailable: "no disponible",
    startsVotingLater: " (empieza a votar cuando empiece la votación)",
    yearlyRate: "Tasa anual para participaciones que votan: {value}",
    votesSinceOpened: (n: number) => `Votos de tus participaciones desde que se abrió la billetera: ${n}`,
    stakeTiming: (age: number, unlock: number) =>
      `Las participaciones cuentan ${age} bloques después de bloquearse; las monedas retiradas del staking se desbloquean después de ${unlock} bloques.`,
  },
  mine: {
    billion: (n: string) => `${n} mil millones`,
    million: (n: string) => `${n} millones`,
    thousand: (n: number) => `${n} mil`,
    shares: (accepted: string, rejected: string) =>
      `Shares: ${accepted} aceptados · ${rejected} rechazados`,
    pausedBattery:
      "En pausa mientras tu computadora funciona con batería. La minería continúa cuando la conectes.",
    pausedHot: "En pausa para que tu computadora se enfríe. La minería continúa sola.",
    paused: "En pausa.",
    copyFailed: "No se pudo copiar. Selecciona el texto y cópialo a mano.",
    earnByMining: "Gana con minería",
    needsFullNode:
      "La minería requiere el modo de nodo completo: un minero construye bloques nuevos, así que necesita la copia propia de la blockchain de esta computadora. Puedes cambiarlo en Configuración, en Conexión.",
    checking: "Verificando…",
    title: "Minar",
    stopMining: "Dejar de minar",
    startMining: "Empezar a minar",
    stop: "Detener",
    start: "Iniciar",
    miningOn: "La minería está activada",
    miningOff: "La minería está desactivada",
    usesBoth:
      "Usa tu procesador y tu tarjeta gráfica. Se pone en pausa automáticamente con batería o si tu computadora se calienta demasiado.",
    usesCpu: "Usa tu procesador. Se pone en pausa automáticamente con batería o si tu computadora se calienta demasiado.",
    preparing: "Preparándose para minar. Tarda unos segundos.",
    lowMemoryFree: (gb: string) =>
      `Minando en el modo de poca memoria, más lento. Libera unos ${gb} GB más de memoria (cierra otros programas) y luego detén e inicia la minería para pasar al modo rápido.`,
    lowMemoryNeeds: (gb: string) =>
      `Minando en el modo de poca memoria, más lento: el modo rápido necesita unos ${gb} GB de memoria libre y no los obtuvo. Cierra otros programas y luego detén e inicia la minería.`,
    threadsSuggestion: (n: number) =>
      plural("es", n, {
        one: `La caché de tu procesador va bien con unos ${n} hilo de minería.`,
        other: `La caché de tu procesador va bien con unos ${n} hilos de minería.`,
      }),
    pausedCap: "En pausa: límite del carril",
    pausedHeadline: "En pausa",
    preparingHeadline: "Preparándose",
    laneCpu: "RandomX (CPU)",
    laneGpu: "KawPow (GPU)",
    atCap: (lane: string) =>
      `${lane} está en su límite de 40 bloques: este tipo de minería encontró 40 de los últimos 100 bloques, el máximo que la red permite a la vez.`,
    capTryGpu: "KawPow (GPU) todavía tiene margen: activa tu tarjeta gráfica en Detalles, más abajo.",
    capTryGpuSimple: "KawPow (GPU) todavía tiene margen: puedes activar tu tarjeta gráfica en el modo avanzado.",
    capTryCpu: "RandomX (CPU) todavía tiene margen: activa la minería con el procesador en Detalles, más abajo.",
    capTryCpuSimple: "RandomX (CPU) todavía tiene margen: puedes activar la minería con el procesador en el modo avanzado.",
    capOtherOn: (lane: string) => `${lane} sigue minando.`,
    capWait: "La minería se reanuda sola en cuanto baje esa proporción. No hace falta hacer nada.",
    gpuStates: {
      dag: "Tarjeta gráfica: creando su conjunto de datos (DAG)… Tarda un minuto o así al empezar a minar y cada unos 5 días.",
      capped: "Tarjeta gráfica: esperando, KawPow está en su límite",
      hot: "Tarjeta gráfica: en pausa para enfriarse",
      battery: "Tarjeta gráfica: en pausa con batería",
      paused: "Tarjeta gráfica: en pausa",
      problem: "Tarjeta gráfica: tuvo un problema, reintentando",
      waiting: "Tarjeta gráfica: esperando trabajo",
      mining: "Tarjeta gráfica: minando",
    },
    gpuHot:
      "La tarjeta gráfica está en pausa para enfriarse. El procesador sigue minando, y la tarjeta vuelve a empezar sola.",
    gpuBattery: "La tarjeta gráfica está en pausa mientras tu computadora funciona con batería.",
    launchWaiting: (date: string, time: string, local: string) =>
      `La minería empieza con el lanzamiento: ${date}, ${time} UTC (${local} en tu hora). Tu minero empezará solo.`,
    launchArriving: "Llega la señal de lanzamiento: la minería empieza en un momento.",
    problem: (problem: string) => `La minería tuvo un problema: ${problem}`,
    gpuProblem: (problem: string) => `La tarjeta gráfica tuvo un problema: ${problem}`,
    gpuNoTempSimple:
      "Tu tarjeta gráfica también puede minar, pero su controlador no informa su temperatura, así que esta app no puede pausarla cuando se calienta. Se queda desactivada a menos que la actives en el Modo avanzado.",
    usesBothNote:
      "La minería usa tu procesador y tu tarjeta gráfica. Cada uno se pone en pausa solo si se calienta demasiado.",
    whereCoinsAppear:
      "Las monedas que ganas aparecen en la pantalla de Inicio en “Aún no se puede gastar” y pasan a “Puedes gastar ahora” unos 100 minutos después de que se encuentra cada bloque. La minería se detiene cuando bloqueas la billetera o cierras la app.",
    miningNow: "Minando ahora",
    usingThreads: (threads: number, max: number) =>
      `Usando ${threads} de los ${max} hilos de tu procesador`,
    speed: (tries: string) => `Velocidad: ${tries} intentos por segundo`,
    eachTry: "Cada intento es una apuesta por el siguiente bloque. Más intentos, más oportunidades.",
    blocksFound: (n: number) => `Bloques encontrados desde que empezaste: ${n}`,
    cpuTemperature: (degrees: string) => `Temperatura del procesador: ${degrees} °C`,
    pausesAbove85: "La minería se pone en pausa sola por encima de 85 °C.",
    gpuSpeed: (tries: string) => `Tarjeta gráfica: ${tries} intentos por segundo`,
    gpuBlocksFound: (n: number) => `Bloques encontrados por la tarjeta gráfica: ${n}`,
    howToMine: "¿Cómo quieres minar?",
    joinPool: "Unirte a un pool {soon}",
    joinPoolText: "Pagos pequeños y constantes. Compartes las recompensas con otros mineros. Lo mejor para la mayoría.",
    mineSolo: "Minar en solitario",
    mineSoloText: "Te quedas con toda la recompensa del bloque cuando encuentras uno, pero podrías esperar días o semanas.",
    pools: "Pools",
    poolsNotOpen:
      "Los pools todavía no están abiertos en esta red, así que no hay ninguno para elegir. Iniciar mina en solitario con esta computadora.",
    colPool: "Pool",
    colPower: "Potencia del pool",
    colFee: "Comisión",
    colShare: "Parte de la red",
    colMiners: "Mineros",
    colMinPayout: "Pago mínimo",
    poolsYouCanJoin: "Pools a los que puedes unirte",
    largePool:
      "Este pool encuentra una gran parte de los bloques. Elegir un pool más pequeño ayuda a mantener Keystead descentralizado, y tus pagos se mantienen más o menos iguales con el tiempo.",
    poolFees:
      "Las comisiones del pool se toman de las recompensas del pool. El 1% del pool oficial de Keystead va al fondo de desarrollo y al pool de liquidez.",
    poolPays:
      "El pool oficial paga en KSTD, BTC y LTC. Quienes minan Monero también pueden minar Keystead a la vez (merge mining) a través de P2Pool, que paga XMR directamente a su propia dirección de Monero.",
    poolPaysMainnet:
      "El pool oficial paga en KSTD en todos los carriles, también a las máquinas de minería. Quienes minan Monero también pueden minar Keystead a la vez (merge mining) a través de P2Pool, que paga XMR directamente a su propia dirección de Monero.",
    // Mainnet: no pool to suggest yet.
    soloLuckNoPools:
      "La minería en solitario depende de la suerte. Podrías encontrar un bloque mañana o pasar un mes sin ninguno.",
    soloLuck:
      "La minería en solitario depende de la suerte. Podrías encontrar un bloque mañana o pasar un mes sin ninguno. Si prefieres ganar un poco cada día, únete a un pool.",
    details: "Detalles",
    threadsLabel: "Hilos del procesador a usar",
    threadsHint: (max: number, threads: number) =>
      `De 1 a ${max}. Déjalo vacío para usar ${threads}, lo que mantiene la computadora cómoda de usar.`,
    stopCpu: "Dejar de minar con el procesador",
    mineCpu: "Minar con el procesador",
    intensityLabel: "Intensidad de la tarjeta gráfica",
    intensityHint: "Más baja mantiene la pantalla más fluida mientras la tarjeta mina, a casi la misma velocidad.",
    intensityLow: "Baja",
    intensityMedium: "Media",
    intensityHigh: "Alta",
    graphicsCard: "Tarjeta gráfica",
    gpuIntro: "Mina de una segunda forma (KawPow) junto al procesador, y se pone en pausa sola por encima de 85 °C.",
    gpuNoTemp:
      " Su controlador no informa su temperatura, así que esta app no puede pausarla cuando se calienta: vigílala tú mismo.",
    stopOn: (name: string) => `Dejar de minar con ${name}`,
    mineOnStopOther: (name: string) => `Minar con ${name} (primero detén la otra tarjeta)`,
    mineOn: (name: string) => `Minar con ${name}`,
    intensityIs: (intensity: string) => `Intensidad: ${intensity}`,
    gpuTemperature: "Temperatura de la tarjeta gráfica: {value}",
    notReportedByDriver: "su controlador no la informa",
    cpuPoolLabel: "Dirección del pool para el procesador (RandomX)",
    gpuPoolLabel: "Dirección del pool para la tarjeta gráfica (KawPow)",
    poolHint: (name: string) => `${name}.`,
    againstNode: "Minando contra: el nodo de esta billetera",
    algorithm: (algorithm: string) => `Algoritmo: ${algorithm} (CPU)`,
    modeFast: "Modo: rápido (2.3 GB de memoria)",
    modeLowMemory: "Modo: poca memoria (256 MB)",
    cpuTemperatureIs: "Temperatura del procesador: {value}",
    notReportedByComputer: "esta computadora no la informa",
    pausesOn: "Se pone en pausa con batería y por encima de 85 °C",
    otherComputer: "Minar en otra computadora",
    otherComputerText:
      "{miner} es el minero de línea de comandos de Keystead para equipos de minería y servidores: sin comisión, y nunca necesita tus claves. Esta configuración le paga a la dirección de recepción actual de esta billetera. Guárdala como {file} junto al programa. Mina contra un nodo de Keystead ({node}), no contra esta app.",
    exportSettings: "Exportar mi configuración para kstd-miner",
    copied: "Copiado",
    copySettings: "Copiar configuración",
  },
  asic: {
    lanes: {
      sha256d: {
        title: "Máquinas SHA-256",
        examples: "las que minan Bitcoin, como un Antminer S19 o un Bitaxe",
      },
      scrypt: {
        title: "Máquinas Scrypt",
        examples: "las que minan Litecoin y Dogecoin, como un Antminer L7",
      },
    },
    copyThe: (label: string) => `Copiar ${label}`,
    copied: "Copiado",
    copy: "Copiar",
    copyFailed: "No se pudo copiar. Selecciona el texto y cópialo a mano.",
    passwordAnything: "Cualquier cosa sirve: el pool no la usa.",
    passwordAnythingParent: (coin: string) =>
      `Cualquier cosa sirve: el pool no la usa. Dónde se pagan tus ${coin} de prueba se elige abajo, en “Cobrar en Bitcoin y Litecoin”.`,
    examplesSentence: (examples: string) => `${examples}.`,
    mergedWith: (coinLower: string, coin: string) =>
      `Mina Keystead y ${coinLower} de prueba al mismo tiempo (la red de prueba de ${coin}), sin trabajo extra para tu máquina.`,
    poolAddress: "Dirección del pool",
    worker: "Worker",
    workerHint:
      "Tu dirección de Keystead, y luego un nombre para esta máquina. Lo que gana se paga a esta dirección.",
    password: "Contraseña",
    startingDifficulty: "Dificultad inicial",
    startingDifficultyHint:
      "Qué tan difícil es cada trabajo que reparte el pool. El pool la ajusta solo a tu máquina, así que deja vacío el ajuste de dificultad de tu máquina.",
    poolPower: "Potencia del pool",
    detailsLabel: (title: string) => `${title}: detalles`,
    protocol: "Protocolo: stratum v1, en la forma de Bitcoin",
    litecoinUnits: " (unidades de dificultad de Litecoin)",
    lowestDifficulty: (d: string) => `Dificultad mínima: ${d}`,
    difficultyAim:
      "La dificultad apunta a un share cada 12 segundos aproximadamente, cambiando como máximo 4× a la vez",
    versionRolling: "Version rolling (ASICBoost): máscara 1fffe000",
    extranonce: "Extranonce2: 4 bytes",
    mergedMining: "Minería combinada: el bloque de Keystead en la coinbase de la moneda principal (ID de cadena 0x4B53)",
    title: "¿Tienes una máquina de minería (ASIC)?",
    intro: (pool: string) =>
      `Una máquina de minería, llamada ASIC, es un dispositivo aparte hecho para hacer un solo tipo de trabajo de minería muy rápido. ${pool} acepta dos tipos. Esta app no controla tu máquina: escribe esta configuración en la propia página de configuración de la máquina, la que abres en un navegador web.`,
    earnsWithParent:
      "En esta red de prueba tu máquina gana monedas de prueba sin valor: Keystead, y bitcoin o litecoin de prueba.",
    earnsKstdOnly:
      "En esta red de prueba tu máquina mina solo Keystead, y gana monedas de prueba sin valor.",
    earnsKstdOnlyMainnet: "Tu máquina mina solo Keystead y cobra en KSTD.",
    machineName: "Nombre de la máquina",
    machineNameHint:
      "Se muestra después de tu dirección, para que puedas distinguir tus máquinas. Letras, dígitos, - y _.",
    gettingAddress: "Obteniendo tu dirección…",
    getPaid: "Cobrar en Bitcoin y Litecoin",
    linkLost: "El pool ya no tiene tu vínculo. Vuelve a vincular tus direcciones para cobrar.",
    linkedNone: "Vinculado. El pool paga a esta billetera las monedas de prueba que ganan tus máquinas.",
    linkedLtc:
      "Vinculado. El pool paga a esta billetera las monedas de prueba que ganan tus máquinas: Litecoin a tu dirección de Litecoin.",
    linkedBtc:
      "Vinculado. El pool paga a esta billetera las monedas de prueba que ganan tus máquinas: Bitcoin a tu dirección de Bitcoin.",
    linkedBoth:
      "Vinculado. El pool paga a esta billetera las monedas de prueba que ganan tus máquinas: Litecoin a tu dirección de Litecoin, Bitcoin a tu dirección de Bitcoin.",
    notLinked:
      "Tu máquina también gana bitcoin o litecoin de prueba. Para cobrarlos, vincula las direcciones de esta billetera con el pool. Hasta entonces, el pool te los guarda.",
    couldNotCheck: "No se pudo verificar el vínculo con el pool en este momento.",
    btcTestnet4: "Bitcoin se paga en testnet4 de Bitcoin, que esta app todavía no muestra.",
    linkingExplained:
      "Vincular firma un mensaje corto con tu dirección de minería, para que solo tú puedas elegir dónde te paga el pool. Primero ves las palabras exactas y las apruebas. No puede mover dinero. Antes tienes que haber minado con esta dirección.",
    turnOnCoins: "Activa Bitcoin o Litecoin en Configuración, en Monedas, para vincularlo.",
    waitingApproval: "Esperando tu aprobación…",
    linkNew: "Vincular mis direcciones nuevas",
    link: "Vincular mis direcciones",
    linked: "Vinculado.",
    heldTitle: "Guardado para ti por el pool",
    heldIntro: "Todavía no está en tu billetera: el pool lo guarda hasta que te paga. Según lo informa el pool.",
    maturing: (amount: string, coin: string) =>
      `${amount} ${coin} madurando: de bloques encontrados recientemente, listos después de 100 bloques más en esa cadena`,
    owed: (amount: string, coin: string) => `${amount} ${coin} esperando el próximo pago`,
    inPayout: (amount: string, coin: string) => `${amount} ${coin} pagándose a ti ahora`,
    noAddress: (coin: string) =>
      `El pool todavía no tiene una dirección de ${coin} para ti. Vincula tus direcciones en “¿Tienes una máquina de minería (ASIC)?” para que pueda pagarte.`,
    paidOnTestnet4: "Se paga en testnet4 de Bitcoin, que esta app todavía no muestra.",
  },
  helperRun: {
    entryTitle: "Tu nodo de ayuda",
    entryPitch: "¿Tienes un equipo siempre encendido? Ejecuta un nodo de ayuda para que otros ganen a través de ti y cobra una comisión sobre sus recompensas.",
    entryButton: "+ Ejecutar un nodo de ayuda",
    entryLine: (n: number, status: string) =>
      `${n} stakes delegados · ${status}`,
    title: "Ejecutar un nodo de ayuda",
    intro: "Vota bloques por otros stakers que te confían sus stakes y gana una comisión sobre sus recompensas, además de las de tu propio stake.",
    alwaysOn: (min: string) =>
      `Es un trabajo que no se apaga. Un nodo de ayuda solo gana mientras está en línea y votando. Necesitarás una máquina siempre encendida (este equipo o un servidor) y un stake propio de al menos ${min} KSTD.`,
    capNote: (cap: string, n: number) =>
      `Ningún nodo de ayuda puede reunir más de unos ${cap} KSTD de stake en total (el límite de concentración, según la cadena; ${n} activos ahora).`,
    notOpen: (block: number, when: string) =>
      `Los nodos de ayuda abren en el bloque ${block} (${when}). Hasta entonces no se puede registrar ni ejecutar nada.`,
    nameLabel: "Nombre que ven los delegadores",
    nameHint: "Solo una etiqueta pública: los delegadores juzgan un nodo por su historial en la cadena, no por su nombre.",
    commissionLabel: "Comisión (%)",
    commissionHint: "Tú eliges, del 0% al 10% de la recompensa de cada voto delegado. Puedes cambiarla después; una subida espera más o menos una semana.",
    payoutLabel: "Pagar mi comisión a",
    payoutHint: "Una dirección nueva de esta billetera, reservada para la comisión, para que veas lo que gana. Nunca la propia clave del nodo.",
    stakeLabel: "Stake propio (KSTD)",
    stakeHint: (min: string, have: string) =>
      `Se bloquea como stake propio del nodo: al menos ${min} KSTD. Tienes ${have} KSTD disponibles.`,
    whereLabel: "Dónde se ejecuta",
    thisComputer: "En este equipo",
    thisComputerNote: "Keystead ejecuta el nodo mientras la app está abierta y la billetera desbloqueada. Con la app cerrada, el nodo no vota ni gana nada.",
    server: "En un servidor",
    serverNote: "Para estar en línea 24/7. Keystead guarda un archivo de clave cifrado para el servidor y muestra los pasos. La clave nunca se muestra ni se guarda sin cifrar.",
    passwordLabel: "Contraseña del archivo de clave",
    passwordHint: "Al menos 8 caracteres. El servidor la necesita al arrancar; aquí no se guarda.",
    passwordAgain: "Escribe la contraseña otra vez",
    passwordsDiffer: "Las dos contraseñas no coinciden.",
    unreachable: "Otros nodos no pueden llegar a este equipo, así que un nodo de ayuda aquí perdería muchos votos y ganaría poco. Arréglalo antes en Configuración, Conexión, o ejecútalo en un servidor.",
    noFee: "Sin tarifa: tu stake propio es el compromiso que te registra.",
    step1: "1. Bloquear el stake propio",
    step2: "2. Registrar el nodo",
    step2Wait: "Regístralo cuando el stake propio esté en un bloque (uno o dos minutos).",
    reviewStake: (amount: string, fee: string) =>
      `Bloquear ${amount} KSTD como stake propio del nodo. Comisión de red: ${fee} KSTD. Las monedas siguen en tu billetera; solo tú puedes retirarlas.`,
    reviewRegister: (name: string, commission: string, fee: string) =>
      `Registrar ${name} con una comisión del ${commission}%. Comisión de red: ${fee} KSTD; no se mueven otras monedas.`,
    reviewUpdate: (commission: string, fee: string) =>
      `Cambiar la comisión al ${commission}%. Comisión de red: ${fee} KSTD.`,
    reviewRetire: (fee: string) =>
      `Retirar tu nodo de ayuda. Comisión de red: ${fee} KSTD.`,
    register: "Registrar nodo",
    confirm: "Confirmar",
    cancel: "Cancelar",
    sent: "Enviado. Cuenta cuando esté en un bloque.",
    startsWhen: "Se activa en un punto de control diario cuando el stake propio tenga un día.",
    verified: "✓ verificado en la cadena",
    reported: "según tu nodo",
    delegations: "Delegaciones recibidas",
    delegationsValue: (n: number, amount: string) =>
      `${n} stakes · ${amount} KSTD`,
    votes: "Votos incluidos esta época",
    votesValue: (carried: number, seats: number) =>
      `${carried} de ${seats}`,
    earned: "Comisión ganada",
    earnedOutside: "Se paga a una dirección fuera de esta billetera",
    capacity: "Capacidad frente al límite",
    capacityValue: (claimed: string, cap: string) =>
      `${claimed} de ${cap} KSTD`,
    uptime: "En marcha desde hace",
    hadPeer: "Con conexión",
    reachableLabel: "Accesible desde fuera",
    yes: "Sí",
    no: "No",
    notKnown: "Aún no se sabe",
    runningHere: "Nodo en marcha en este equipo · mantén la app abierta para seguir votando",
    notRunningHere: "Ahora no está en marcha en este equipo: funciona con la app abierta y la billetera desbloqueada, una vez registrado.",
    onServer: "Funciona en tu servidor",
    serverSteps: "Configuración en el servidor",
    status: (s: string) =>
      `${({ working: "Activo", starting: "Iniciando", degraded: "Perdió sus votos la última época", "not working": "No funciona", retiring: "Retirándose", staking: "Esperando el stake propio", "key missing": "Falta la clave en este ordenador", "ready to register": "Listo para registrar" } as Record<string, string>)[s] ?? s}`,
    changeCommission: "Cambiar comisión",
    commissionNow: (p: string) =>
      `Comisión actual: ${p}%`,
    commissionPending: (p: string, block: number) =>
      `Cambia al ${p}% desde el bloque ${block}`,
    commissionRule: "Una bajada se aplica en el siguiente punto de control diario. Una subida espera al menos 7 (una semana más o menos), para que los delegadores puedan irse antes.",
    commissionFrom: (block: number) =>
      `Este cambio se aplica desde el bloque ${block}.`,
    retire: "Retirar nodo",
    retireNote: "Los stakes delegados vuelven a votar desde sus propias billeteras en el siguiente punto de control. Tu stake propio sigue bloqueado hasta que lo retires.",
  },
};
