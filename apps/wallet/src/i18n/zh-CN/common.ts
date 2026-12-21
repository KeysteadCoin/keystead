// Draft translation (zh-CN), not yet checked by a native speaker.
import type { Messages } from "../en";
// Shared words and the app frame (App.tsx, components.tsx, api.ts).
export const common: Messages["common"] = {
  language: "语言",
  draftTranslation:
    "翻译草稿，尚未经母语人士审校。如果有任何内容看起来不对或不清楚，请在转账或更改安全设置之前切换到英文。",
  somethingWentWrong: "出了点问题。",
  starting: "正在启动…",
  back: "返回",
  connectionTitle: "这个应用如何连接",
  connectionIntro: "你之后可以在设置中更改。如果不确定，请保留全节点：这是最安全的选择。",
  testNetworkBadge: "测试网络：这些币没有价值",
  setupStep: (step: number, of: number) => `第 ${step} 步，共 ${of} 步`,
  setupProgress: "设置进度",
  // Said once, in the always-visible figures, while KSTD has no price (ADR 0094, step 2).
  priceNote: "KSTD 有市场价格后，才会显示美元价值。",
  // The app itself (Rust, not this page) asks for the approval in a window of its own,
  // so nothing on the page can send money by itself (pentest F-17).
  approveHint: "随后你的电脑会在一个单独的窗口中再次询问，并显示金额和地址。在你在那里批准之前，什么都不会发送。",
  // The same, for a staking move (review M4): it pays no one, so no address.
  approveMoveHint: "随后你的电脑会在一个单独的窗口中再次询问，并显示金额。在你在那里批准之前，什么都不会发生。",
  passwordTooShort: "请至少使用 8 个字符。",
  passwordsDiffer: "两次输入的密码不一致。",
  qrOfAddress: "你的地址二维码",
  loading: "正在加载…",
  stillLoading: "仍在加载。钱包正忙，通常是在同步某种币。它一响应，这部分就会显示。",
  couldNotLoad: (reason: string) => `这部分无法加载：${reason}`,
  retry: "重试",
};
