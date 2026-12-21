// Draft translation (es), not yet checked by a native speaker.
import type { Messages } from "../en";
import { plural } from "../plural";

// Strings for screens/Bitcoin.tsx, Ethereum.tsx, Monero.tsx, Solana.tsx.
export const coins: Messages["coins"] = {
  // A coin's name in running text ("Receive bitcoin"); Latin script stays
  // undeclined in Russian.
  names: { bitcoin: "bitcoin", litecoin: "litecoin" },
  /** Words the coins' screens share. Coin names and tickers come in as arguments. */
  shared: {
    priceNotAvailable: "precio aún no disponible",
    testCoins: "monedas de prueba, sin valor",
    /** `dollars` is already written out, "$3,000.00". */
    aboutDollars: (dollars: string) => `aprox. ${dollars}`,
    priceOutOfDate: " (precio desactualizado)",
    outOfDate: " (desactualizado)",
    perCoin: (price: string, ticker: string) => ` · $${price} por ${ticker}`,
    atBlock: (height: string) => ` · bloque ${height}`,
    inYourWallet: "En tu billetera (solo tus claves pueden moverlo)",
    canBeSentNow: "Se puede enviar ahora.",
    /** `what` is an amount with its ticker, or several joined. */
    notSpendableYet: (what: string) => `Aún no se puede gastar: ${what}`,
    plusNotSpendableYet: (amount: string, ticker: string) =>
      `+${amount} ${ticker} que aún no se pueden gastar`,
    open: (name: string) => `Abrir ${name}`,
    receive: (what: string) => `Recibir ${what}`,
    send: (what: string) => `Enviar ${what}`,
    giveAddress: (what: string) =>
      `Dale esta dirección a quien te va a pagar en ${what}, o deja que escanee el código.`,
    qrLabel: (what: string) => `Código QR de tu dirección de ${what}`,
    yourAddress: (what: string) => `Tu dirección de ${what}`,
    copyFailed: "No se pudo copiar. Selecciona la dirección y cópiala a mano.",
    copied: "Copiado",
    copyAddress: "Copiar dirección",
    waitTitle: "Este pago espera 24 horas",
    waitBody:
      "{amount} a {address} es un pago grande a una dirección a la que no has pagado antes. Para protegerte de estafas, se podrá enviar dentro de 24 horas. No se firma nada hasta entonces, y puedes cancelarlo en cualquier momento.",
    goBack: "Volver",
    waitThenSend: "Esperar 24 horas y luego enviar",
    checkBeforeSend: "Revisa antes de enviar",
    youAreSending:
      "Estás enviando {amount} a {address}. Con la comisión de red de {fee}, saldrán {total} de tu billetera. Esto no se puede deshacer.",
    newRecipient:
      "Nunca has enviado a esta dirección. Revisa cada carácter: el dinero enviado a una dirección equivocada no se puede recuperar.",
    approveInWindow: "Apruébalo en la ventana que se abrió…",
    sendNow: "Enviar ahora",
    paymentsWaiting: (what: string) => `Pagos de ${what} en espera`,
    waitingItem: "{amount} a {address}",
    readyToSend: " · listo para enviar",
    canBeSentFrom: (when: string) => ` · se puede enviar desde ${when}`,
    reviewAndSend: "Revisar y enviar",
    cancelThisPayment: "Cancelar este pago",
    canSendUpTo: "Puedes enviar hasta {amount}",
    canSendUpToLessFee: "Puedes enviar hasta {amount}, menos la comisión de red.",
    sentOnItsWay: (network: string) => `Enviado. Va en camino a la red de ${network}: {txid}`,
    /** `list` is the waiting list's heading, quoted. */
    scheduled: (amount: string, when: string, list: string) =>
      `Programado. ${amount} se podrá enviar desde ${when}; estará en “${list}”.`,
    theirAddress: (name: string) => `Su dirección de ${name}`,
    amount: "Monto",
    reviewSend: "Revisar envío",
    history: (name: string) => `Historial de ${name}`,
    noPayments: (what: string) => `Todavía no hay pagos de ${what}.`,
    sent: (amount: string, ticker: string) => `Enviado ${amount} ${ticker}`,
    received: (amount: string, ticker: string) => `Recibido ${amount} ${ticker}`,
    notInBlockYet: "Todavía no está en un bloque",
    confirming: (n: number, needed: number) => `Confirmando (${n} de ${needed} bloques)`,
    confirmed: (n: number) =>
      plural("es", n, { one: `Confirmado (${n} bloque)`, other: `Confirmado (${n} bloques)` }),
    speedUp: "Acelerar",
  },
  /** Bitcoin, and Litecoin on the same screens: `lower` is the coin's name mid-sentence. */
  btc: {
    confirmWords:
      "Los pagos de Bitcoin normalmente se confirman en menos de una hora. Si va lento, puedes acelerarlo desde el Historial.",
    arriving: "llegando, todavía no está en un bloque",
    change: "cambio de tu propio pago, hasta que esté en un bloque",
    maturing: "recompensas de minería, hasta que maduren",
    leftToday: (left: string) => `Todavía puedes enviar unos $${left} hoy (todas las monedas juntas).`,
    onlySendHere: (lower: string) =>
      `Envía solo ${lower} aquí. Otras monedas enviadas a esta dirección se pierden.`,
    /** The bold start of `highFee`. */
    highFeeStrong: (fee: string) => `La comisión de red es ${fee}`,
    highFee: "{fee}, más de una décima parte de lo que estás enviando.",
    highFeeHelp: "Si no es lo que querías, vuelve y envía más, o elige una comisión más baja.",
    feeWholeNumber: (unit: string) =>
      `Escribe la comisión como un número entero de ${unit}, o déjala vacía.`,
    feeRate: (unit: string) => `Tasa de comisión (${unit})`,
    feeRateHint: "Déjala vacía para usar la tasa actual de la red.",
    waitingNote: (n: number, lower: string) =>
      plural("es", n, {
        one: `Hay un pago de ${lower} en espera: mira Enviar ${lower}.`,
        other: `Hay ${n} pagos de ${lower} en espera: mira Enviar ${lower}.`,
      }),
    // NATIVE REVIEW before mainnet (BTC review): gettingReady, readyChecked, readyLeft, readyThen.
    gettingReady: (lower: string) => `Preparando ${lower} para tu nueva billetera`,
    readyChecked: (checked: number, ofAbout: number) =>
      `Revisados ${checked.toLocaleString("es")} de unos ${ofAbout.toLocaleString("es")} bloques`,
    // NATIVE REVIEW before mainnet (LTC review M-4): restoringHistory.
    restoringHistory: (name: string, block: number, of: number) =>
      `Restaurando el historial de ${name}: bloque ${block.toLocaleString("es")} de ${of.toLocaleString("es")}. Puede tardar una hora; tu saldo aparecerá cuando termine.`,
    readyLeft: (secs: number) => {
      if (secs < 60) return "Falta menos de un minuto";
      const min = Math.round(secs / 60);
      if (min < 90) return plural("es", min, { one: "Falta un minuto aprox.", other: `Faltan unos ${min} minutos` });
      const h = Math.round(min / 60);
      return plural("es", h, { one: "Falta una hora aprox.", other: `Faltan unas ${h} horas` });
    },
    readyThen: "Tu dirección aparecerá aquí cuando termine. Puedes salir de esta pantalla: sigue en marcha.",
  },
  ltc: {
    confirmWords: "Los pagos de Litecoin normalmente se confirman en pocos minutos.",
  },
  eth: {
    usdcOnEthereum: "USDC en Ethereum",
    giveAddress: "Dale esta dirección a quien te va a pagar, o deja que escanee el código.",
    receiveNoteUsdc:
      "USD Coin funciona sobre Ethereum: esta es la misma dirección que la de tu ETH. Envía solo ETH y USDC aquí, por ahora en la red de prueba de Ethereum (Sepolia). Otras monedas enviadas a esta dirección se pierden. Es la misma dirección que muestra MetaMask para tu frase de recuperación.",
    receiveNoteEth:
      "Tus USDC usan esta misma dirección. Envía solo ETH y USDC aquí, por ahora en la red de prueba de Ethereum (Sepolia). Otras monedas enviadas a esta dirección se pierden. Es la misma dirección que muestra MetaMask para tu frase de recuperación.",
    usdcFreeze: "El emisor de USDC, Circle, puede congelar los USDC de cualquier dirección.",
    youAreSendingEth:
      "Estás enviando {amount} a {address}. Con una comisión de red de como máximo {fee}, saldrán como máximo {total} de tu billetera. Esto no se puede deshacer.",
    youAreSendingUsdc:
      "Estás enviando {amount} a {address}, con una comisión de red de como máximo {fee}. Esto no se puede deshacer.",
    usdcFeeInEth: "USD Coin funciona sobre Ethereum, así que la comisión se paga con un poco de ETH.",
    timing:
      "Normalmente entra en un bloque en menos de un minuto; la persona a la que pagas puede gastarlo cuando Ethereum lo vuelve definitivo, unos 13 minutos después. La comisión cobrada suele ser menor que el máximo mostrado.",
    highFee: "La comisión de red podría ser más de una décima parte de lo que estás enviando.",
    paymentsWaiting: "Pagos de ETH y USDC en espera",
    canSendUpToUsdc: "Puedes enviar hasta {amount}. La comisión se paga en ETH.",
    networkFee: "Comisión de red",
    speedLow: "Baja (puede esperar si suben las comisiones)",
    speedMedium: "Media",
    speedHigh: "Alta (la más rápida)",
    cancelTitle: "¿Cancelar este pago?",
    speedUpTitle: "¿Acelerar este pago?",
    cancelExplain:
      "En su lugar, esta billetera se paga a sí misma nada, con una comisión más alta. Si la cancelación entra primero en un bloque, el pago nunca ocurre; si el pago llega primero, la cancelación no hace nada.",
    speedUpExplain: "Se vuelve a enviar el mismo pago con una comisión más alta, para que entre antes en un bloque.",
    newFee: (extra: string) =>
      `Nueva comisión de red: como máximo {fee} (${extra} ETH más cuentan para el límite de hoy).`,
    cancelThePayment: "Cancelar el pago",
    speedItUp: "Acelerarlo",
    onTheirWay: "En camino",
    sentToNetwork: "Enviado a la red de Ethereum: {txid}",
    cancelling: (what: string) => `Cancelando: ${what}`,
    signedAgo: (minutes: number, fee: string) =>
      plural("es", minutes, {
        one: `· firmado hace ${minutes} minuto · comisión de como máximo ${fee} ETH`,
        other: `· firmado hace ${minutes} minutos · comisión de como máximo ${fee} ETH`,
      }),
    speedUpCancel: "Acelerar la cancelación",
    cancelPayment: "Cancelar pago",
    useHigherFee: "Usar la comisión más alta de todos modos",
    toAddress: " a {address}",
    fromAddress: " de {address}",
    derived: " · calculado a partir de tu saldo; no se muestra quién lo envió",
    fee: (fee: string) => `· comisión ${fee} ETH`,
    feeUpTo: (fee: string) => `· comisión de hasta ${fee} ETH`,
    aboutTime: (when: string) => `· aprox. ${when}`,
    ethereumBlock: (block: number) => ` · bloque de Ethereum ${block}`,
    stillChecking:
      "Algunos de tus pagos de ETH y USDC todavía se están verificando y aparecerán aquí cuando terminen.",
    noPayments: "Todavía no hay pagos de ETH ni de USDC.",
    /** Joins "0.1 ETH" and "5 USDC". */
    and: " y ",
    confirmingNote: "Recibido; se podrá gastar cuando Ethereum lo vuelva definitivo, en unos 13 minutos.",
    receiveButton: "Recibir",
  },
  xmr: {
    stillLooking: "Todavía buscando tus XMR",
    receiveNote:
      "Envía solo XMR aquí, por ahora en la red de prueba de Monero (stagenet). Otras monedas enviadas a esta dirección se pierden. Cada vez que recibes, obtienes una dirección nueva, para que quienes te pagan no puedan vincular tus pagos; todas pertenecen a tu única frase de recuperación, y Cake Wallet también las encuentra.",
    receiveSpendNote:
      "El dinero que recibes se puede gastar después de 10 bloques, unos 20 minutos. Monero oculta los montos y quién pagó a quién, así que solo esta billetera puede ver que el dinero es tuyo.",
    newAddress: "Nueva dirección",
    mainAddress:
      "Dirección principal (se muestra en las exportaciones; es mejor recibir pagos en una dirección nueva): {address}",
    yourMainAddress: "Tu dirección principal de XMR",
    youAreSending:
      "Estás enviando {amount} a {address}. Con la comisión de red de como máximo {fee} (normalmente mucho menos), saldrán como máximo {total} de tu billetera. Esto no se puede deshacer.",
    timing:
      "La otra billetera puede gastarlo después de 10 bloques, unos 20 minutos. Hasta que tu pago esté en un bloque, las monedas que usa no se cuentan como tuyas para gastar.",
    handedToNodes:
      "Entregado a nodos de Monero. Cuenta como enviado cuando esté en un bloque, en unos minutos: {txid}",
    /** Advanced mode's fee priority for a payment (monerod's first three). */
    priorityLegend: "¿Qué tan rápido debe ir?",
    priorityLow: "Lento y más barato",
    priorityNormal: "Normal",
    priorityElevated: "Más rápido (comisión más alta)",
    priorityHint:
      "Una comisión más alta hace que el pago entre antes en un bloque cuando Monero está ocupado. Lo máximo que puede costar es igual en cada opción.",
    /** The priority chosen, restated on the review (Advanced mode). */
    priorityChosen: "Velocidad de la comisión: {speed}",
    /** Faster's rate was above the wallet's most per unit of weight (XMR review #7). */
    feeCapped:
      "La comisión de la red Monero para Más rápido supera ahora lo máximo que paga esta billetera, así que este pago paga ese máximo y puede tardar más de lo que suele tardar Más rápido.",
    tryAgainNow: "Ya puedes volver a intentar el pago.",
    /** The bold start of `ringExplain`. */
    ringFailed: "La última vez no se pudo hacer un pago.",
    ringExplain:
      "{failed} Para mantener tus pagos privados, Monero mezcla cada uno con otros de la cadena. Volver a intentarlo les muestra a los nodos de Monero un poco más sobre cuáles monedas son tuyas, así que espera a que tú decidas. Si falló porque los nodos no respondieron, es mejor esperar un rato antes.",
    tryAgain: "Intentar de nuevo",
    chooseMonth: "Elige un mes y un año.",
    findTitle: "Encuentra tus XMR",
    findIntro:
      "Monero oculta quién es dueño de qué, así que esta billetera revisa la cadena por sí misma buscando dinero que sea tuyo. Necesita saber desde dónde empezar.",
    usedElsewhere: "¿Usaste estas palabras en otra billetera, como Cake Wallet?",
    usedYes: "Sí, o no estoy seguro",
    usedNo: "No, solo en Keystead",
    searchAllNote:
      "La billetera busca en toda la cadena. Es lento: puede tardar muchas horas, y la app tiene que seguir abierta. Mientras tanto puedes usar el resto de la billetera.",
    searchEverything: "Buscar en todo",
    whenMade: "¿Más o menos cuándo creaste esta billetera?",
    whenMadeNote:
      "Empieza una semana antes de esa fecha. Si no estás seguro, elige un mes anterior: solo tarda más.",
    startLooking: "Empezar a buscar",
    heavyBlock: (height: number) =>
      `El bloque de Monero ${height} es demasiado pesado para revisarlo rápido, así que la billetera se detuvo ahí para que esta computadora siga respondiendo. Dejarlo pasar puede mantener ocupada la computadora un rato.`,
    letThrough: "Dejarlo pasar",
    aboutMinutes: (n: number) =>
      plural("es", n, { one: `aprox. ${n} minuto`, other: `aprox. ${n} minutos` }),
    aboutHours: (n: number) =>
      plural("es", n, { one: `aprox. ${n} hora`, other: `aprox. ${n} horas` }),
    /** `time` is `aboutMinutes` or `aboutHours`. */
    confirmingIncoming: (n: number, needed: number, time: string) =>
      `Aún no se puede gastar: confirmando, ${n} de ${needed} bloques (faltan ${time})`,
    lockedUntilBlock: (block: string) =>
      `Aún no se puede gastar: quien lo envió lo bloqueó hasta el bloque ${block}`,
    lockedUntilTime: (time: string) => `Aún no se puede gastar: quien lo envió lo bloqueó hasta ${time}`,
    locked: "Aún no se puede gastar: quien lo envió lo bloqueó",
    stillLookingHistory: "Todavía revisando la cadena de Monero: podrían faltar algunos pagos.",
    miningReward: (amount: string) => `Recompensa de minería ${amount} XMR`,
    sendingAtMost: (amount: string) => `Enviando como máximo ${amount} XMR`,
    networkFee: (fee: string) => ` · comisión de red ${fee} XMR`,
    feeIncluded: " · comisión de red incluida",
    someChange: " · una parte vuelve como cambio",
    lockedNote:
      "El dinero de Monero se puede gastar 10 bloques después de llegar, unos 20 minutos (las recompensas de minería después de 60 bloques, unas 2 horas).",
    onTheirWay: (n: number) =>
      plural("es", n, {
        one: `${n} pago va en camino. La billetera se lo vuelve a entregar a nodos de Monero cada 2 minutos hasta que esté en un bloque.`,
        other: `${n} pagos van en camino. La billetera se los vuelve a entregar a nodos de Monero cada 2 minutos hasta que estén en un bloque.`,
      }),
    lookingFrom: (block: string) => ` · buscando desde el bloque ${block}`,
    screenNote:
      "Esta computadora no puede impedir capturas de esta pantalla. Asegúrate de que nadie pueda verla, y no compartas tu pantalla.",
    exportTitle: "Exportar claves de Monero",
    exportIntro:
      "Para usar los XMR de esta billetera en otra billetera de Monero. Tu frase de recuperación ya los cubre: solo necesitas esto para una billetera que no acepta las palabras de Keystead.",
    whatToShow: "Qué mostrar",
    viewOnly: "Solo lectura: permite que otra billetera vea estos XMR, pero no los gaste",
    everything: "Todo: la semilla de Monero de 25 palabras y la clave de gasto, que pueden gastarlos",
    /** The bold start of `fullWarning`. */
    fullWarningStrong: "Las 25 palabras y la clave de gasto pueden gastar todos estos XMR.",
    fullWarning:
      "{strong} Cualquiera que las vea puede llevárselos. Tu frase de recuperación también cubre todas las demás monedas de esta billetera.",
    understood: "Entiendo, y nadie puede ver mi pantalla",
    walletPassword: "La contraseña de tu billetera",
    cancel: "Cancelar",
    checking: "Verificando…",
    show: "Mostrar",
    yourKeys: "Tus claves de Monero",
    yourViewOnly: "Tu exportación de Monero de solo lectura",
    network: "Red",
    mainAddressLabel: "Dirección principal",
    restoreHeight: "Altura de restauración",
    restoreHeightUnknown: "Desconocida: restaura desde el inicio de la cadena (más lento)",
    privateViewKey: "Clave privada de visualización",
    privateSpendKey: "Clave privada de gasto",
    seedTitle: "Semilla de Monero de 25 palabras",
    restoreHelp:
      "En Monero GUI, Feather, Cake Wallet o Monerujo, elige restaurar desde una semilla de 25 palabras e indica la altura de restauración de arriba.",
    writeDown: "Anótalas a mano si las necesitas. No se pueden copiar desde aquí.",
    savedTo:
      "Guardado, cifrado, en {path}. La herramienta de recuperación de Keystead (kstd-xmr-recover --open) lo abre con la contraseña del archivo.",
    choosePassword:
      "Elige una contraseña para el archivo. Sin ella, nadie puede abrir el archivo, ni siquiera tú. No guardes el archivo en carpetas que se sincronizan con la nube. Nunca reemplaza un archivo que ya esté ahí.",
    filePassword: "Contraseña del archivo (al menos 8 caracteres)",
    filePasswordAgain: "La contraseña del archivo otra vez",
    chooseWhere: "Elegir dónde guardar",
    saveAnyway: "Guardar ahí de todos modos",
    saveEncrypted: "Guardar cifrado…",
    doneHide: "Listo, ocultarlas",
    filePasswordsDiffer: "Las dos contraseñas del archivo no coinciden.",
  },
  sol: {
    keptForRent: (amount: string) => `+${amount} SOL reservados para la renta`,
    receiveNote:
      "Envía solo SOL aquí, por ahora en la red de prueba de Solana (devnet). Otras monedas enviadas a esta dirección se pierden. Es la misma dirección que muestran Phantom y Solflare para tu frase de recuperación.",
    timing: "Los pagos de SOL normalmente llegan en menos de un minuto.",
    highFee: "La comisión de red es más de una décima parte de lo que estás enviando.",
    stillChecking: "Algunos de tus pagos de SOL todavía se están verificando y aparecerán aquí cuando terminen.",
    failed: (amount: string) => `Pago de Solana fallido: comisión de ${amount} SOL`,
    /** `sign` is "−" or "+". */
    other: (sign: string, amount: string) => `Otra actividad de Solana: ${sign}${amount} SOL`,
    refused: "Rechazado por la red",
    confirmed: "Confirmado",
    rentNote:
      "Solana exige que cada cuenta en uso tenga al menos esta cantidad (su mínimo de renta), así que esta billetera la mantiene ahí.",
  },
};
