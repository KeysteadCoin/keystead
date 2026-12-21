// Strings for screens/Onboarding.tsx, Family.tsx, Inheritance.tsx.
import { plural } from "../plural";

export const setup = {
  welcome: {
    title: "Welcome to Keystead",
    tagline: "Your keys, your ground.",
    intro:
      "This wallet keeps your money on your own computer. Nobody else holds it, and nobody else can lose it.",
    create: "Create a new wallet",
    haveWords: "I already have recovery words",
    withPeople: "Recover with my people",
    duration: "Takes about 3 minutes. No account, email or ID needed.",
    connectsLight: "Connects in light mode, through other people's nodes.",
    connectsFull: "Connects with its own full node on this computer (recommended).",
    lightSaved: "Light mode is saved and starts after a restart.",
    fullSaved: "Full-node mode is saved and starts after a restart.",
    changeConnection: "Change how it connects",
    testnetStillHere: "Your testnet wallet is still on this computer. Open Keystead (testnet) to use it.",
  },
  password: {
    choose: "Choose a password",
    chooseHint: "It opens the wallet on this computer. At least 8 characters.",
    repeat: "Type the password again",
  },
  create: {
    title: "Create a new wallet",
    forgetNote:
      "If you forget this password, your recovery words (next step) are the only way back in.",
    creating: "Creating…",
    submit: "Create wallet",
  },
  restore: {
    passwordTitle: "Choose a password",
    wordsCorrect: "Your recovery words are correct. Now choose a password for this computer.",
    bitcoinTakesTime:
      "If you use Bitcoin in this wallet, finding your bitcoin can take up to a few hours and download about 12 GB. Your coins are safe on the Bitcoin network meanwhile, and the rest of the wallet works as usual.",
    restoring: "Restoring…",
    submit: "Restore wallet",
    title: "Restore your wallet",
    intro:
      "Type your recovery words in order, one in each box. You can also paste them all at once.",
    howMany: "How many words do you have?",
    wordCount: (n: number) => `${n} words`,
    wordsLabel: "Your recovery words",
    wordN: (n: number) => `Word ${n}`,
    didNotFit: (n: number) =>
      plural("en", n, {
        one: `${n} pasted word did not fit. A recovery phrase has 12 or 24 words.`,
        other: `${n} pasted words did not fit. A recovery phrase has 12 or 24 words.`,
      }),
    continue: "Continue",
    unknownWord: (n: number, word: string) =>
      `Word ${n} ("${word}") is not one of the recovery words. Check the spelling.`,
  },
  unlock: {
    title: "Welcome back",
    password: "Password",
    opening: "Opening…",
    submit: "Open wallet",
  },
  backup: {
    noMatch: "That does not match. Check what you wrote down and try again.",
    checkTitle: "Check your recovery words",
    checkIntro: "Type these words from your paper copy.",
    wordNumber: (n: number) => `Word number ${n}`,
    showAgain: "Show the words again",
    check: "Check",
    title: "Write down your recovery words",
    onlyWay: "This is the only way to get your money back if this computer breaks.",
    howToKeep:
      "Write the words on paper, in order, and keep the paper somewhere safe. Anyone who sees them can take your money, so do not photograph them or store them online.",
    neverType:
      "Never type these words into a website or give them to anyone, even someone who says they're from Keystead.",
    wordsLabel: "Recovery words",
    wroteAll: (n: number) => `I wrote all ${n} words down on paper`,
    wroteAllUnknown: "I wrote all the words down on paper",
    continue: "Continue",
  },
  preferences: {
    title: "A few choices",
    howMuch: "How much should the wallet show?",
    simple: "Simple (recommended): just what you need",
    advanced: "Advanced: also fees, technical details and logs",
    textSize: "Text size",
    sizeNormal: "Normal",
    sizeLarge: "Large",
    sizeLarger: "Larger",
    highContrast: "High contrast: darker text and stronger borders",
    comingLater:
      "Coming later: showing amounts in your own currency. To use other people's nodes instead of running the network software here, choose light mode in Settings, under Connection.",
    changeLater: "You can change these later in Settings.",
    finish: "Finish",
  },
  family: {
    splits: {
      twoOfThree: "3 people, any 2 of them together (recommended)",
      threeOfFive: "5 people, any 3 of them together",
    },
    pieceEmpty: "Type the words from the paper, in order, with spaces between them.",
    pieceUnknownWord: (n: number) =>
      `Word ${n} is not one of the recovery-piece words. Check the spelling.`,
    pieceWordCount: (n: number) => `${n} words (a piece has 20 or 33).`,
    beforeYouStart: "Before you start, know this:",
    anyCanTake: (n: number) =>
      `Any ${n} of your people, acting together, can take everything, with no warning.`,
    chooseWisely:
      "{warning} Choose people who wouldn't team up against you, ideally people who don't know each other well.",
    lostPiece: "If someone loses their piece, it is gone. You can make new pieces.",
    oldPiecesStillWork: (n: number) =>
      `Making new pieces does not cancel old ones: any ${n} old pieces still work. To shut someone out for good, move your money to a new wallet and make pieces for that.`,
    replacingNote:
      "Your old pieces will still work after this. New pieces only stop old and new ones being mixed.",
    howManyPeople: "How many people?",
    personN: (n: number) => `Person ${n}`,
    personHint: "A first name, printed on their page.",
    yourPassword: "Your password",
    passwordHint: "Pieces are as powerful as your recovery words.",
    folderNext:
      "Next you choose a folder. One page per person is saved there for you to print. The words are never shown on screen.",
    folderWarning:
      "Together the pages are as powerful as your recovery words. Choose a folder only you can open, ideally a USB stick you unplug afterwards. Avoid folders that sync to the internet (such as OneDrive, Dropbox or iCloud) and folders other people use.",
    saving: "Saving…",
    savePages: "Choose a folder and save the pages",
    practiceIntro: (n: number) =>
      `Ask ${n} of your people to read you their piece, and type them here. Nothing is kept and no money moves.`,
    pieceN: (n: number) => `Piece ${n}`,
    practiceOk: "✓ These pieces rebuild your wallet.",
    practiceWrong:
      "✗ These pieces do not rebuild this wallet. They may be from another wallet or an older set.",
    done: "Done",
    checking: "Checking…",
    check: "Check",
    deleted: (n: number) =>
      plural("en", n, {
        one: `Deleted ${n} page. On most disks deleting is not a secure wipe, so keep this computer protected.`,
        other: `Deleted ${n} pages. On most disks deleting is not a secure wipe, so keep this computer protected.`,
      }),
    title: "Family recovery",
    intro:
      "If you lose your recovery words, people you trust can help you get back in. Each gets a printed piece; no single piece can do anything on its own.",
    testOnly: "Test networks only until this feature has been independently audited.",
    pagesSaved:
      "Pages saved. Print each one, give it to its person, then delete the files here.",
    setUp: "Set up family recovery",
    anyOfPeople: (threshold: number, count: number) => `Any ${threshold} of ${count} people`,
    madeOn: "{people}, made on {date}.",
    holdersLabel: "People holding a piece",
    gaveTo: (name: string) => `I gave this piece to ${name}`,
    notAllGiven: "Not every piece has been given out yet.",
    stillSaved: "The pages are still saved on this computer:",
    printThenDelete: "Print them, give them out, then delete them.",
    deleteFiles: "Delete the files",
    practice: "Practice recovery",
    makeNew: "Make new pieces",
    recoveredTitle: "Your recovery words",
    recoveredLead: "Your people's pieces rebuilt your recovery words.",
    writeAgain:
      "Write them down on paper again, in order, and keep the paper somewhere safe. Anyone who sees them can take your money.",
    wordsLabel: "Recovery words",
    wroteAll: (n: number) => `I wrote all ${n} words down on paper`,
    continue: "Continue",
    recoverTitle: "Recover with my people",
    recoverIntro:
      "Ask your people for their pieces, in person or on the phone, and type each one here. You need as many as you chose when you made them (usually 2).",
    addPiece: "Add another piece",
    rebuilding: "Rebuilding…",
    rebuild: "Rebuild my recovery words",
  },
  inheritance: {
    wholeWait: "the whole wait",
    startSentence: (wait: string) =>
      `This money moves into your inheritance plan, still yours to spend, and your heir can take any of it left untouched for ${wait}.`,
    unstakeSentence: (wait: string) =>
      `This stops the owner's stake earning and starts unlocking it. It stays in the plan, so the owner can still take it back. Your wait starts again: you can claim it once it has been left untouched for ${wait}.`,
    sentences: {
      refresh:
        "This money moves within your plan, so your heir's wait starts again for the money moved.",
      end: "This money moves out of the plan to an ordinary address, and your heir can no longer claim it.",
      leftovers: "This money left at an ended plan's address moves to an ordinary address of yours.",
      claim: "This money from the inheritance moves into your wallet, where only you can spend it.",
    },
    titles: {
      start: "Check before you start the plan",
      refresh: "Check before you restart the wait",
      end: "Check before you end the plan",
      leftovers: "Check before you move the leftovers",
      claim: "Check before you claim",
      unstake: "Check before you unstake",
    },
    buttons: {
      start: "Start the plan",
      refresh: "I'm still here",
      end: "End the plan",
      leftovers: "Move it out",
      claim: "Claim now",
      unstake: "Unstake it",
    },
    networkFee: "Network fee: {amount}",
    highFee: "The network fee is more than a tenth of the money being moved.",
    cancelsDropped:
      "This also uses money from an earlier payment the network dropped, so that one can never go through as well.",
    goBack: "Go back",
    working: "Working…",
    sent: "Sent to the network. It counts once it is in a block, usually within a minute or two.",
    reminderLabel: "Inheritance reminder",
    heirCanClaimNow: "Your heir can claim your money now.",
    heirCouldClaimIn: (when: string) => `Your heir could claim your money in ${when}.`,
    lessThanADay: "less than a day",
    // Null only if the wallet has no figure; shown as it always was.
    aboutDays: (n: number | null) =>
      plural("en", n ?? 0, { one: `about ${n ?? "?"} day`, other: `about ${n ?? "?"} days` }),
    restartReminder:
      "{warning} If you are still using this wallet, restart the wait. Opening the app does not restart it by itself.",
    coverageTitle: "Which money the plan covers",
    coverageLabel: "Coverage",
    coverageKstdName: "KSTD:",
    coverageKstd:
      "{coin} covered, including what you receive and stake while the plan is on. Stakes made before it are not. Rewards paid to an older address (for example by mining started before the plan) join it when you press \"I'm still here\".",
    coverageSoonName: "Bitcoin, Litecoin, Dogecoin:",
    coverageSoon: "{coin} not covered yet.",
    coverageNeverName: "Monero, Ethereum and others:",
    coverageNever: "{coin} not covered.",
    beforeYouStart: "Before you start, know this:",
    untouchedWarning:
      "If your money sits untouched for the whole wait, your heir can take all of it, with no further warning.",
    onlyStillHere:
      "{warning} Only pressing \"I'm still here\" restarts the wait for all your spendable money. A payment restarts it only for the money it uses, and money you receive starts its own wait. Opening the app does nothing.",
    stakedDuring:
      "Money you stake while the plan is on is covered, but \"I'm still here\" can't restart its wait: to restart it, unstake and stake again. If your heir unstakes it, the money stays in the plan and they wait again.",
    stakedBefore:
      "Money you have already staked stays outside the plan. To include it, unstake it; once it unlocks, \"I'm still here\" moves it in.",
    letterNoSecret:
      "The letter you print for your heir holds no secret. It can't move money, but anyone who reads it can see how much is in the plan.",
    heirCode: "Your heir's code",
    heirCodeHint:
      "Ask your heir to open their Keystead wallet, go to Settings, then Inheritance, and press \"Show my heir code\". It is a public key: it can't move money.",
    howLong: "How long must your money sit untouched before your heir can take it?",
    review: "Review",
    letterTitle: "A letter for your heir",
    letterIntro:
      "A page to print and give your heir: plain steps and the code their wallet needs. No recovery words, keys or passwords are in it.",
    heirName: "Your heir's first name",
    heirNameHint: "Printed at the top of the letter.",
    letterSaved: (path: string) => `Letter saved: ${path}. Print it and give it to your heir.`,
    saving: "Saving…",
    saveLetter: "Choose a folder and save the letter",
    copyFailed: "Could not copy. Select the code and copy it by hand.",
    heirTitle: "If someone names you as their heir",
    claimsLost:
      "This wallet forgot the inheritances it was waiting for. Add each one again with the code from its letter.",
    showHeirCode: "Show my heir code",
    yourHeirCode: "Your heir code. Give it to the person naming you; it can't move any money.",
    copied: "Copied",
    copyCode: "Copy the code",
    addInheritance: "Add an inheritance",
    addInheritanceHint:
      "Type the claim code from the letter you were given. Looking for an older plan's money can take several minutes; you can use the rest of the wallet meanwhile.",
    lookingForIt: "Looking for it… this can take several minutes",
    add: "Add",
    inheritancesLabel: "Inheritances",
    waiting: "Waiting: {amount}{claimable}{wait}",
    moreClaimableIn: (when: string) => ` · more of it is claimable in ${when} if untouched`,
    firstClaimableIn: (when: string) => ` · the first of it is claimable in ${when} if untouched`,
    waitLabel: (label: string) => ` · wait ${label}`,
    stakedByOwner:
      "Staked by the owner: {amount}. It can't be claimed while it stays staked. If it is unstaked, it stays in the plan and its wait starts again.",
    stakesReady: (n: number) =>
      plural("en", n, {
        one: "One of the owner's stakes has waited long enough for you to unstake it.",
        other: `${n} of the owner's stakes have waited long enough for you to unstake them, one at a time.`,
      }),
    unstake: "Unstake",
    readyToClaim:
      "Ready to claim: {amount}. Until you claim it, the owner can still take it back.",
    claim: "Claim",
    title: "Inheritance",
    intro:
      "Name someone who can take your money if it sits untouched for a long time. Until then, only you can move it.",
    setUp: "Set up an inheritance plan",
    beingSetUp:
      "Your plan is being set up: waiting for the network to put it in a block. Money goes to it from then on.",
    inThePlan: "In the plan: {amount}",
    untouchedFor: "Any of it left untouched for {wait} can be taken by your heir.{later}",
    claimSomeNow: " Your heir can claim some of it now.",
    firstTakenIn: (n: number) => ` The first of it could be taken in about ${n} days.`,
    stakedInPlan:
      "Staked in the plan: {amount}. \"I'm still here\" can't restart its wait{unstakeIn}. To restart it, unstake and stake again.",
    heirUnstakeIn: (n: number) => `; your heir could unstake it in about ${n} days`,
    outsidePlan:
      "Outside the plan: {amount} (for example a reward that just became spendable). \"I'm still here\" moves it in.",
    maturingOutside:
      "Still maturing or unlocking, outside the plan: {amount}. Once it is spendable, \"I'm still here\" moves it in.",
    stakedOutside:
      "Staked before the plan started, and not covered: {amount}. To include it, unstake it; once it unlocks, \"I'm still here\" moves it in.",
    leftovers:
      "Still at the address of a plan you ended: {amount}. Your heir could still claim it after the wait.",
  },
};
