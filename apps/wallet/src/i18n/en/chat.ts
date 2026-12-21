import { plural } from "../plural";

// Strings for screens/Chat.tsx.
export const chat = {
  title: "Chat",
  opening: "Opening chat…",
  unavailable: "Chat isn't available right now.",
  relaysExplained:
    "Relays are computers that hold your messages until the other person's app picks them up. They can't read them. Ask whoever runs your node, or name nodes you trust, as host:port.",
  relayCount: (n: number) =>
    plural("en", n, { one: `Messages go through ${n} relay.`, other: `Messages go through ${n} relays.` }),
  relayCountProject: (n: number) =>
    plural("en", n, {
      one: `Messages go through ${n} relay, run by the Keystead project.`,
      other: `Messages go through ${n} relays, run by the Keystead project.`,
    }),
  relayLabel: (n: number) => `Relay ${n}`,
  relayLabelOptional: (n: number) => `Relay ${n} (optional)`,
  runByProject: "Run by the Keystead project",
  backToChats: "Back to chats",
  someone: "Someone",
  you: "You",
  them: "them",
  send: "Send",
  message: "Message",
  messages: "Messages",
  noMessages: "No messages yet.",
  comingSoon: "Coming soon",
  newCount: (n: number) => `${n} new`,
  addSomeone: "Add someone",
  whoToAsk: "Who to ask",
  setUp: {
    title: "Set up chat",
    notHereYet: "This wallet's chats aren't on this computer yet.",
    bringBackHeading: "Bring my chats back",
    bringBackIntro:
      "Your contacts are kept, encrypted, on the relays you used before. Name at least one of them. Chat then starts again with each contact on its own. Some may need a new invite; the list shows which.",
    whatHappened: "What happened",
    looking: "Looking…",
    bringBack: "Bring my chats back",
    freshHeading: "Or start fresh",
    freshWarning:
      "You'll start with no contacts. Anyone you chatted with before will need a new invite from you.",
    freshRelays:
      "The new chat uses the relays named above, if any. Your old chat's backup there is replaced, so it never comes back by mistake.",
    yesStartFresh: "Yes, start fresh",
    startFresh: "Start fresh",
  },
  otherChat: {
    text: "You started a new chat for this wallet on another device, so this chat isn't backed up on some of your relays. If you restore your wallet, you get the other chat back.",
    confirm:
      "The chat on the other device stops being backed up, and this one comes back if you restore.",
    yesKeep: "Yes, keep this chat",
    keepUsing: "Keep using this chat",
  },
  chooseRelays: {
    title: "Choose your chat relays",
    save: "Save relays",
  },
  chooseName: {
    label: "Your name in chat",
    hint: "People you invite see this. You can change it in Settings.",
    save: "Save name",
  },
  add: {
    copyFailed: "Copying didn't work. Select the invite and copy it by hand.",
    scanIntro: "Point the camera at the chat invite on their screen, or use a picture of it.",
    already:
      "You already chat with {contact}. Use this new invite only if {name} sent it to you themselves. If you're not sure, cancel it.",
    keepIt: (name: string) => `${name} sent it: keep it`,
    cancelIt: "Cancel it",
    done: `Done. They'll show as "waiting for them" until their app answers, which happens the next time it's open. You can write to them already.`,
    ok: "OK",
    inviteHeading: "Invite someone",
    inviteIntro:
      "Show them this code, or send them the invite another way. Each invite is for one person.",
    inviteQr: "QR code of your chat invite",
    yourInvite: "Your invite",
    worksUntil: (time: string) => `Works until ${time}.`,
    copied: "Copied",
    copyInvite: "Copy invite",
    makeAnother: "Make another",
    makeInvite: "Make an invite",
    useInviteHeading: "Use an invite someone gave you",
    pasteInvite: "Paste their invite",
    connect: "Connect",
    scanQr: "Scan a QR code",
  },
  request: {
    youAskedFor: "You asked for {amount}",
    theyAskFor: "{name} asks for {amount}",
    unreadableAmount: "money, but the amount can't be read",
    toldPaid: (name: string) =>
      `You told ${name} you paid this. History shows whether it went through.`,
    pay: "Pay",
    cantPay: "This request can't be paid from this wallet.",
    youSaidPaid: "You said you paid · transaction {transaction}",
    theySaidPaid: "{name} says they paid{transaction}. Check History to see whether it has arrived.",
    paidTransaction: "· transaction {transaction}",
  },
  thread: {
    encrypted: "End-to-end encrypted",
    noAnswer: (name: string) =>
      `No answer from ${name} yet. Their app may be gone, or changed since your backup. One of you can send the other a new invite instead.`,
    stopWaitingNote:
      "If you stop waiting, what you wrote meanwhile goes only if they answer after all.",
    stopWaiting: "Stop waiting",
    reconnecting: (name: string) =>
      `Reconnecting with ${name}. This happens on its own the next time their app is open; messages you write now go then.`,
    needsReconnect:
      "To talk again after bringing your chats back, one of you needs a new invite from the other.",
    waitingAnswer: "Waiting for them to answer. Messages you write now go once their app does.",
    pendingInvite: "You used a new invite from them that they haven't answered yet.",
    cancelThatInvite: "Cancel that invite",
    checkSafety: "Check safety code",
    safetyIntro:
      "Read this code to each other in person or on a call. If yours match, nobody is listening in between you.",
    askForMoney: "Ask for money",
    askIntro: "They'll see a request to pay this wallet, and can choose to pay it.",
    amountKstd: "Amount (KSTD)",
    whatFor: "What it's for (optional)",
    sendRequest: "Send request",
  },
  group: {
    noOneToAdd:
      "No one to add yet: only people who have answered your invite can be in a group.",
    newTitle: "New group",
    newIntro:
      "You run the group: you choose who's in it. Each person you pick is asked, and joins when they say yes. Up to 32 people.",
    name: "Group name",
    create: "Create group",
    inviteTo: (name: string) => `Invite to ${name}`,
    aGroup: "a group",
    askedYouIn:
      "{admin} asked you into the group {group}. Everyone in it can read what you write there.",
    noName: "with no name",
    join: "Join",
    noThanks: "No thanks",
    memberNotConnected: "Someone (not connected yet)",
    runsIt: "runs it",
    notConnectedYet: "not connected yet",
    removeConfirm: (name: string) => `Remove ${name}? They'll get nothing more from the group.`,
    yesRemove: "Yes, remove",
    remove: "Remove",
    fallbackTitle: "Group",
    theAdmin: "the person who runs it",
    itsAdmin: "Its admin",
    waitingLetIn: (admin: string) =>
      `Waiting for ${admin} to let you in. This happens the next time their app is open.`,
    removed: (admin: string) =>
      `You're no longer in this group: ${admin} removed you, or closed it. What was written before stays here.`,
    left: "You left this group. What was written before stays here.",
    needsCheck:
      "This group came back from your backup, which may be older than its last change. Check who's in it before anyone hears from you: remove anyone who shouldn't be there, then confirm.",
    everyoneListed: "Everyone listed should be in it",
    waiting: (n: number) =>
      plural("en", n, {
        one: `${n} message waits for someone whose app hasn't connected to yours yet. It goes once theirs is open.`,
        other: `${n} messages wait for someone whose app hasn't connected to yours yet. It goes once theirs is open.`,
      }),
    whoIsIn: (n: number) => `Who's in it (${n})`,
    whoIsInAsked: (n: number, asked: number) => `Who's in it (${n}, ${asked} asked)`,
    youRunIt:
      "You run this group. Each person's safety code is yours with theirs: read it to each other to be sure who they are.",
    adminRunsIt: (admin: string) =>
      `${admin} runs this group and says who's in it. Each person's safety code is yours with theirs: read it to each other to be sure who they are.`,
    members: "Members",
    askThem: "Ask them",
    addPeople: "Add people",
    someoneGone: "Someone no longer in it",
    writeHint: "Everyone in the group can read what you write here.",
    closeConfirm: (title: string) =>
      `Close ${title}? Everyone in it is told it's closed, and nobody can write in it again.`,
    leaveConfirm: (title: string, admin: string) =>
      `Leave ${title}? You won't get its messages any more. ${admin} can ask you back.`,
    yesClose: "Yes, close it",
    yesLeave: "Yes, leave",
    close: "Close the group",
    leave: "Leave the group",
    stateCheck: "Check who's in it",
    stateJoining: "Joining…",
    stateRemoved: "No longer in it",
    stateLeft: "Left",
  },
  contactState: {
    noAnswer: "No answer yet",
    reconnecting: "Reconnecting…",
    needsReconnect: "Needs a new invite",
    waiting: "Waiting for them",
  },
  list: {
    pickConversation: "Pick a conversation",
    onlyYou: "Only you and the people you chat with can read your messages.",
    noOneYet: "No one yet. Use Add someone to invite a friend, or to use an invite they sent you.",
    problems: "Chat problems",
    conversations: "Conversations",
    newGroup: "+ New group",
    addSomeone: "+ Add someone",
    officialHeading: "Official Keystead channels",
    official: "Official channels",
    groupInvites: "Group invites",
    groups: "Groups",
    groupLine: (n: number) => `${n} in it · encrypted`,
    direct: "Direct messages",
    noneYet: "None yet.",
    people: "People",
    encrypted: "Encrypted",
    onlyYouAdd: "Only people you add can message you directly.",
  },
  // The official channels' words, from the prototype (wallet-prototype.dc.html, Chat).
  channels: {
    dev: {
      name: "Keystead Developers",
      sub: "Updates from the team",
      about:
        "Updates from the team, each post signed by a team key and checked by this app before it is shown.",
    },
    general: {
      name: "General chat",
      sub: "Meet other Keystead users",
      about:
        "An open room for everyone. People may not be who they say: only team members show a checked mark.",
      placeholder: "Say hello to everyone",
      warn: "Anyone can post here. People may not be who they say: only team members show ✓. Never share your recovery phrase, and never send coins to someone who messages you first.",
    },
    ideas: {
      name: "Suggestions",
      sub: "Ideas for Keystead, with votes",
      about:
        "Post an idea for Keystead; others can vote for it. Votes show interest, not a count of everyone.",
      placeholder: "Suggest an improvement",
      sendLabel: "Post",
    },
    requests: {
      name: "New coin and token requests",
      sub: "Vote on what gets added to Trade",
      about: "Ask for a coin or token to be added to Trade, and vote on others' requests.",
      placeholder: "Request a coin or token",
      sendLabel: "Request",
    },
  },
  channel: {
    publicChannel: "Public channel · team posts are signed and verified",
    neverFirst:
      "The team will never message you first or ask for your recovery phrase. Anyone who does is a scammer.",
    noPosts: "No posts yet.",
    posts: "Posts",
    team: "Keystead team ✓",
    voteFor: (n: number) =>
      plural("en", n, { one: `Vote for this (${n} vote)`, other: `Vote for this (${n} votes)` }),
    onlyTeam:
      "Only verified Keystead team members post here. Have an idea? Post it in Suggestions.",
  },
};
