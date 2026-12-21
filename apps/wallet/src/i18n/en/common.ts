// Shared words and the app frame (App.tsx, components.tsx, api.ts).
export const common = {
  language: "Language",
  draftTranslation:
    "Draft translation, not yet checked by a native speaker. If anything reads wrong or unclear, switch to English before you send money or change a safety setting.",
  somethingWentWrong: "Something went wrong.",
  starting: "Starting…",
  back: "Back",
  connectionTitle: "How this app connects",
  connectionIntro:
    "You can change this later in Settings. If you are not sure, keep the full node: it is the safest choice.",
  testNetworkBadge: "Test network: these coins have no value",
  setupStep: (step: number, of: number) => `Step ${step} of ${of}`,
  setupProgress: "Setup progress",
  // Said once, in the always-visible figures, while KSTD has no price (ADR 0094, step 2).
  priceNote: "Dollar values appear once KSTD has a market price.",
  // The app itself (Rust, not this page) asks for the approval in a window of its own,
  // so nothing on the page can send money by itself (pentest F-17).
  approveHint:
    "Your computer then asks once more, in a window of its own, showing the amount and address. Nothing is sent until you approve it there.",
  // The same, for a staking move (review M4): it pays no one, so no address.
  approveMoveHint:
    "Your computer then asks once more, in a window of its own, showing the amount. Nothing happens until you approve it there.",
  passwordTooShort: "Use at least 8 characters.",
  passwordsDiffer: "The two passwords do not match.",
  qrOfAddress: "QR code of your address",
  // A panel waiting for the wallet, or that couldn't load (owner report on 0.2.2:
  // Settings panels stayed blank for 30-45 s). Never a blank panel.
  loading: "Loading…",
  stillLoading:
    "Still loading. The wallet is busy, often syncing a coin. This part appears as soon as it answers.",
  couldNotLoad: (reason: string) => `This part couldn't load: ${reason}`,
  retry: "Try again",
};
