// Draft translation (es), not yet checked by a native speaker.
import type { Messages } from "../en";
// Strings for screens/Onboarding.tsx, Family.tsx, Inheritance.tsx.
import { plural } from "../plural";

export const setup: Messages["setup"] = {
  welcome: {
    title: "Te damos la bienvenida a Keystead",
    tagline: "Tus claves, tu terreno.",
    intro:
      "Esta billetera guarda tu dinero en tu propia computadora. Nadie más lo tiene, y nadie más puede perderlo.",
    create: "Crear una billetera nueva",
    haveWords: "Ya tengo palabras de recuperación",
    withPeople: "Recuperar con mis personas de confianza",
    duration: "Tarda unos 3 minutos. No necesitas cuenta, correo ni identificación.",
    connectsLight: "Se conecta en modo ligero, a través de nodos de otras personas.",
    connectsFull: "Se conecta con su propio nodo completo en esta computadora (recomendado).",
    lightSaved: "El modo ligero quedó guardado y empieza después de reiniciar.",
    fullSaved: "El modo de nodo completo quedó guardado y empieza después de reiniciar.",
    changeConnection: "Cambiar cómo se conecta",
    testnetStillHere: "Tu billetera de testnet sigue en este ordenador. Abre Keystead (testnet) para usarla.",
  },
  password: {
    choose: "Elige una contraseña",
    chooseHint: "Abre la billetera en esta computadora. Al menos 8 caracteres.",
    repeat: "Escribe la contraseña otra vez",
  },
  create: {
    title: "Crear una billetera nueva",
    forgetNote:
      "Si olvidas esta contraseña, tus palabras de recuperación (siguiente paso) son la única forma de volver a entrar.",
    creating: "Creando…",
    submit: "Crear billetera",
  },
  restore: {
    passwordTitle: "Elige una contraseña",
    wordsCorrect: "Tus palabras de recuperación son correctas. Ahora elige una contraseña para esta computadora.",
    // NATIVE REVIEW before mainnet (BTC review): bitcoinTakesTime.
    bitcoinTakesTime:
      "Si usas Bitcoin en esta billetera, encontrar tus bitcoins puede tardar hasta unas horas y descargar unos 12 GB. Mientras tanto tus monedas están seguras en la red de Bitcoin, y el resto de la billetera funciona como siempre.",
    restoring: "Restaurando…",
    submit: "Restaurar billetera",
    title: "Restaura tu billetera",
    intro:
      "Escribe tus palabras de recuperación en orden, una en cada casilla. También puedes pegarlas todas a la vez.",
    howMany: "¿Cuántas palabras tienes?",
    wordCount: (n: number) => `${n} palabras`,
    wordsLabel: "Tus palabras de recuperación",
    wordN: (n: number) => `Palabra ${n}`,
    didNotFit: (n: number) =>
      plural("es", n, {
        one: `${n} palabra pegada no cupo. Una frase de recuperación tiene 12 o 24 palabras.`,
        other: `${n} palabras pegadas no cupieron. Una frase de recuperación tiene 12 o 24 palabras.`,
      }),
    continue: "Continuar",
    unknownWord: (n: number, word: string) =>
      `La palabra ${n} (“${word}”) no es una de las palabras de recuperación. Revisa cómo está escrita.`,
  },
  unlock: {
    title: "Hola de nuevo",
    password: "Contraseña",
    opening: "Abriendo…",
    submit: "Abrir billetera",
  },
  backup: {
    noMatch: "Eso no coincide. Revisa lo que anotaste e inténtalo de nuevo.",
    checkTitle: "Revisa tus palabras de recuperación",
    checkIntro: "Escribe estas palabras desde tu copia en papel.",
    wordNumber: (n: number) => `Palabra número ${n}`,
    showAgain: "Mostrar las palabras otra vez",
    check: "Revisar",
    title: "Anota tus palabras de recuperación",
    onlyWay: "Esta es la única forma de recuperar tu dinero si esta computadora se descompone.",
    howToKeep:
      "Escribe las palabras en papel, en orden, y guarda el papel en un lugar seguro. Cualquiera que las vea puede llevarse tu dinero, así que no les tomes foto ni las guardes en internet.",
    neverType:
      "Nunca escribas estas palabras en un sitio web ni se las des a nadie, aunque diga que es de Keystead.",
    wordsLabel: "Palabras de recuperación",
    wroteAll: (n: number) => `Anoté las ${n} palabras en papel`,
    wroteAllUnknown: "Anoté todas las palabras en papel",
    continue: "Continuar",
  },
  preferences: {
    title: "Algunas opciones",
    howMuch: "¿Cuánto debe mostrar la billetera?",
    simple: "Simple (recomendado): solo lo que necesitas",
    advanced: "Avanzado: también comisiones, detalles técnicos y registros",
    textSize: "Tamaño del texto",
    sizeNormal: "Normal",
    sizeLarge: "Grande",
    sizeLarger: "Más grande",
    highContrast: "Alto contraste: texto más oscuro y bordes más marcados",
    comingLater:
      "Más adelante: mostrar los montos en tu propia moneda. Para usar nodos de otras personas en lugar de ejecutar aquí el software de la red, elige el modo ligero en Configuración, en Conexión.",
    changeLater: "Puedes cambiar esto más tarde en Configuración.",
    finish: "Terminar",
  },
  family: {
    splits: {
      twoOfThree: "3 personas, 2 cualesquiera de ellas juntas (recomendado)",
      threeOfFive: "5 personas, 3 cualesquiera de ellas juntas",
    },
    pieceEmpty: "Escribe las palabras del papel, en orden, con espacios entre ellas.",
    pieceUnknownWord: (n: number) =>
      `La palabra ${n} no es una de las palabras de las partes de recuperación. Revisa cómo está escrita.`,
    pieceWordCount: (n: number) => `${n} palabras (una parte tiene 20 o 33).`,
    beforeYouStart: "Antes de empezar, debes saber esto:",
    anyCanTake: (n: number) =>
      `${n} cualesquiera de tus personas, actuando juntas, pueden llevarse todo, sin aviso.`,
    chooseWisely:
      "{warning} Elige personas que no se pondrían de acuerdo contra ti, idealmente personas que no se conozcan mucho entre sí.",
    lostPiece: "Si alguien pierde su parte, se perdió. Puedes crear partes nuevas.",
    oldPiecesStillWork: (n: number) =>
      `Crear partes nuevas no anula las anteriores: ${n} partes anteriores cualesquiera siguen funcionando. Para dejar fuera a alguien para siempre, mueve tu dinero a una billetera nueva y crea partes para esa.`,
    replacingNote:
      "Tus partes anteriores seguirán funcionando después de esto. Las partes nuevas solo impiden que se mezclen las anteriores con las nuevas.",
    howManyPeople: "¿Cuántas personas?",
    personN: (n: number) => `Persona ${n}`,
    personHint: "Un nombre de pila, impreso en su página.",
    yourPassword: "Tu contraseña",
    passwordHint: "Las partes son tan poderosas como tus palabras de recuperación.",
    folderNext:
      "Luego eliges una carpeta. Ahí se guarda una página por persona para que la imprimas. Las palabras nunca se muestran en pantalla.",
    folderWarning:
      "Juntas, las páginas son tan poderosas como tus palabras de recuperación. Elige una carpeta que solo tú puedas abrir, idealmente una memoria USB que desconectes después. Evita carpetas que se sincronizan con internet (como OneDrive, Dropbox o iCloud) y carpetas que usan otras personas.",
    saving: "Guardando…",
    savePages: "Elegir una carpeta y guardar las páginas",
    practiceIntro: (n: number) =>
      `Pídeles a ${n} de tus personas que te lean su parte, y escríbelas aquí. No se guarda nada y no se mueve dinero.`,
    pieceN: (n: number) => `Parte ${n}`,
    practiceOk: "✓ Estas partes reconstruyen tu billetera.",
    practiceWrong:
      "✗ Estas partes no reconstruyen esta billetera. Pueden ser de otra billetera o de un juego anterior.",
    done: "Listo",
    checking: "Verificando…",
    check: "Revisar",
    deleted: (n: number) =>
      plural("es", n, {
        one: `Se borró ${n} página. En la mayoría de los discos, borrar no es un borrado seguro, así que mantén protegida esta computadora.`,
        other: `Se borraron ${n} páginas. En la mayoría de los discos, borrar no es un borrado seguro, así que mantén protegida esta computadora.`,
      }),
    title: "Recuperación familiar",
    intro:
      "Si pierdes tus palabras de recuperación, personas de tu confianza pueden ayudarte a volver a entrar. Cada una recibe una parte impresa; ninguna parte sola puede hacer nada.",
    testOnly: "Solo en redes de prueba hasta que esta función haya sido auditada de forma independiente.",
    pagesSaved:
      "Páginas guardadas. Imprime cada una, dásela a su persona, y luego borra los archivos aquí.",
    setUp: "Configurar la recuperación familiar",
    anyOfPeople: (threshold: number, count: number) => `${threshold} cualesquiera de ${count} personas`,
    madeOn: "{people}, creado el {date}.",
    holdersLabel: "Personas que tienen una parte",
    gaveTo: (name: string) => `Le di esta parte a ${name}`,
    notAllGiven: "Todavía no se han entregado todas las partes.",
    stillSaved: "Las páginas siguen guardadas en esta computadora:",
    printThenDelete: "Imprímelas, entrégalas, y luego bórralas.",
    deleteFiles: "Borrar los archivos",
    practice: "Practicar la recuperación",
    makeNew: "Crear partes nuevas",
    recoveredTitle: "Tus palabras de recuperación",
    recoveredLead: "Las partes de tus personas reconstruyeron tus palabras de recuperación.",
    writeAgain:
      "Anótalas otra vez en papel, en orden, y guarda el papel en un lugar seguro. Cualquiera que las vea puede llevarse tu dinero.",
    wordsLabel: "Palabras de recuperación",
    wroteAll: (n: number) => `Anoté las ${n} palabras en papel`,
    continue: "Continuar",
    recoverTitle: "Recuperar con mis personas de confianza",
    recoverIntro:
      "Pídeles a tus personas sus partes, en persona o por teléfono, y escribe cada una aquí. Necesitas tantas como elegiste cuando las creaste (normalmente 2).",
    addPiece: "Agregar otra parte",
    rebuilding: "Reconstruyendo…",
    rebuild: "Reconstruir mis palabras de recuperación",
  },
  inheritance: {
    wholeWait: "toda la espera",
    startSentence: (wait: string) =>
      `Este dinero pasa a tu plan de herencia, sigue siendo tuyo para gastar, y tu heredero puede llevarse lo que quede sin tocar durante ${wait}.`,
    unstakeSentence: (wait: string) =>
      `Esto hace que la participación en staking del dueño deje de generar recompensas y empieza a desbloquearla. Se queda en el plan, así que el dueño todavía puede recuperarla. Tu espera vuelve a empezar: podrás reclamarla cuando haya quedado sin tocar durante ${wait}.`,
    sentences: {
      refresh:
        "Este dinero se mueve dentro de tu plan, así que la espera de tu heredero vuelve a empezar para el dinero movido.",
      end: "Este dinero sale del plan hacia una dirección normal, y tu heredero ya no puede reclamarlo.",
      leftovers: "Este dinero que quedó en la dirección de un plan terminado pasa a una dirección normal tuya.",
      claim: "Este dinero de la herencia pasa a tu billetera, donde solo tú puedes gastarlo.",
    },
    titles: {
      start: "Revisa antes de iniciar el plan",
      refresh: "Revisa antes de reiniciar la espera",
      end: "Revisa antes de terminar el plan",
      leftovers: "Revisa antes de mover lo que quedó",
      claim: "Revisa antes de reclamar",
      unstake: "Revisa antes de retirar del staking",
    },
    buttons: {
      start: "Iniciar el plan",
      refresh: "Sigo aquí",
      end: "Terminar el plan",
      leftovers: "Moverlo",
      claim: "Reclamar ahora",
      unstake: "Retirarlo del staking",
    },
    networkFee: "Comisión de red: {amount}",
    highFee: "La comisión de red es más de una décima parte del dinero que se mueve.",
    cancelsDropped:
      "Esto también usa dinero de un pago anterior que la red descartó, así que ese pago ya nunca podrá realizarse.",
    goBack: "Volver",
    working: "Procesando…",
    sent: "Enviado a la red. Cuenta cuando esté en un bloque, normalmente en uno o dos minutos.",
    reminderLabel: "Recordatorio de herencia",
    heirCanClaimNow: "Tu heredero ya puede reclamar tu dinero.",
    heirCouldClaimIn: (when: string) => `Tu heredero podría reclamar tu dinero en ${when}.`,
    lessThanADay: "menos de un día",
    // Null only if the wallet has no figure; shown as it always was.
    aboutDays: (n: number | null) =>
      plural("es", n ?? 0, { one: `aprox. ${n ?? "?"} día`, other: `aprox. ${n ?? "?"} días` }),
    restartReminder:
      "{warning} Si todavía usas esta billetera, reinicia la espera. Abrir la app no la reinicia por sí solo.",
    coverageTitle: "Qué dinero cubre el plan",
    coverageLabel: "Cobertura",
    coverageKstdName: "KSTD:",
    coverageKstd:
      "{coin} cubierto, incluido lo que recibas y pongas en staking mientras el plan está activo. Lo que pusiste en staking antes no. Las recompensas pagadas a una dirección anterior (por ejemplo, por minería que empezó antes del plan) se suman cuando presionas “Sigo aquí”.",
    coverageSoonName: "Bitcoin, Litecoin, Dogecoin:",
    coverageSoon: "{coin} todavía no cubiertos.",
    coverageNeverName: "Monero, Ethereum y otros:",
    coverageNever: "{coin} no cubiertos.",
    beforeYouStart: "Antes de empezar, debes saber esto:",
    untouchedWarning:
      "Si tu dinero queda sin tocar durante toda la espera, tu heredero puede llevárselo todo, sin más aviso.",
    onlyStillHere:
      "{warning} Solo presionar “Sigo aquí” reinicia la espera para todo tu dinero que se puede gastar. Un pago la reinicia solo para el dinero que usa, y el dinero que recibes empieza su propia espera. Abrir la app no hace nada.",
    stakedDuring:
      "El dinero que pongas en staking mientras el plan está activo queda cubierto, pero “Sigo aquí” no puede reiniciar su espera: para reiniciarla, retíralo del staking y vuelve a ponerlo. Si tu heredero lo retira del staking, el dinero se queda en el plan y vuelve a esperar.",
    stakedBefore:
      "El dinero que ya tienes en staking se queda fuera del plan. Para incluirlo, retíralo del staking; cuando se desbloquee, “Sigo aquí” lo mete en el plan.",
    letterNoSecret:
      "La carta que imprimes para tu heredero no contiene ningún secreto. No puede mover dinero, pero cualquiera que la lea puede ver cuánto hay en el plan.",
    heirCode: "El código de tu heredero",
    heirCodeHint:
      "Pídele a tu heredero que abra su billetera Keystead, vaya a Configuración, luego a Herencia, y presione “Mostrar mi código de heredero”. Es una clave pública: no puede mover dinero.",
    howLong: "¿Cuánto tiempo debe quedar tu dinero sin tocar antes de que tu heredero pueda llevárselo?",
    review: "Revisar",
    letterTitle: "Una carta para tu heredero",
    letterIntro:
      "Una página para imprimir y darle a tu heredero: pasos sencillos y el código que necesita su billetera. No contiene palabras de recuperación, claves ni contraseñas.",
    heirName: "El nombre de pila de tu heredero",
    heirNameHint: "Se imprime al principio de la carta.",
    letterSaved: (path: string) => `Carta guardada: ${path}. Imprímela y dásela a tu heredero.`,
    saving: "Guardando…",
    saveLetter: "Elegir una carpeta y guardar la carta",
    copyFailed: "No se pudo copiar. Selecciona el código y cópialo a mano.",
    heirTitle: "Si alguien te nombra su heredero",
    claimsLost:
      "Esta billetera olvidó las herencias que estaba esperando. Agrega cada una otra vez con el código de su carta.",
    showHeirCode: "Mostrar mi código de heredero",
    yourHeirCode: "Tu código de heredero. Dáselo a la persona que te nombra; no puede mover dinero.",
    copied: "Copiado",
    copyCode: "Copiar el código",
    addInheritance: "Agregar una herencia",
    addInheritanceHint:
      "Escribe el código de reclamo de la carta que te dieron. Buscar el dinero de un plan anterior puede tardar varios minutos; mientras tanto puedes usar el resto de la billetera.",
    lookingForIt: "Buscándolo… esto puede tardar varios minutos",
    add: "Agregar",
    inheritancesLabel: "Herencias",
    waiting: "En espera: {amount}{claimable}{wait}",
    moreClaimableIn: (when: string) => ` · se podrá reclamar más en ${when} si nadie lo toca`,
    firstClaimableIn: (when: string) => ` · la primera parte se podrá reclamar en ${when} si nadie la toca`,
    waitLabel: (label: string) => ` · espera de ${label}`,
    stakedByOwner:
      "En staking por el dueño: {amount}. No se puede reclamar mientras siga en staking. Si se retira del staking, se queda en el plan y su espera vuelve a empezar.",
    stakesReady: (n: number) =>
      plural("es", n, {
        one: "Una de las participaciones en staking del dueño ya esperó lo suficiente para que la retires del staking.",
        other: `${n} participaciones en staking del dueño ya esperaron lo suficiente para que las retires del staking, una a la vez.`,
      }),
    unstake: "Retirar del staking",
    readyToClaim:
      "Listo para reclamar: {amount}. Hasta que lo reclames, el dueño todavía puede recuperarlo.",
    claim: "Reclamar",
    title: "Herencia",
    intro:
      "Nombra a alguien que pueda llevarse tu dinero si queda sin tocar durante mucho tiempo. Hasta entonces, solo tú puedes moverlo.",
    setUp: "Configurar un plan de herencia",
    beingSetUp:
      "Tu plan se está configurando: esperando a que la red lo ponga en un bloque. A partir de entonces el dinero va al plan.",
    inThePlan: "En el plan: {amount}",
    untouchedFor: "Tu heredero puede llevarse cualquier parte que quede sin tocar durante {wait}.{later}",
    claimSomeNow: " Tu heredero ya puede reclamar una parte.",
    firstTakenIn: (n: number) =>
      plural("es", n, {
        one: ` La primera parte se podría llevar en aprox. ${n} día.`,
        other: ` La primera parte se podría llevar en aprox. ${n} días.`,
      }),
    stakedInPlan:
      "En staking dentro del plan: {amount}. “Sigo aquí” no puede reiniciar su espera{unstakeIn}. Para reiniciarla, retíralo del staking y vuelve a ponerlo.",
    heirUnstakeIn: (n: number) =>
      plural("es", n, {
        one: `; tu heredero podría retirarlo del staking en aprox. ${n} día`,
        other: `; tu heredero podría retirarlo del staking en aprox. ${n} días`,
      }),
    outsidePlan:
      "Fuera del plan: {amount} (por ejemplo, una recompensa que se acaba de poder gastar). “Sigo aquí” lo mete en el plan.",
    maturingOutside:
      "Todavía madurando o desbloqueándose, fuera del plan: {amount}. Cuando se pueda gastar, “Sigo aquí” lo mete en el plan.",
    stakedOutside:
      "Puesto en staking antes de que empezara el plan, y no cubierto: {amount}. Para incluirlo, retíralo del staking; cuando se desbloquee, “Sigo aquí” lo mete en el plan.",
    leftovers:
      "Todavía en la dirección de un plan que terminaste: {amount}. Tu heredero todavía podría reclamarlo después de la espera.",
  },
};
