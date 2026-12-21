// Explorer's display rules. The data itself comes from Rust (api.ts:
// explorerSummary, explorerBlocks, explorerLookup; app-core's read-only
// explorer.rs), and search is read there too (WIRING.md, Explorer).
import type { ExplorerBlock } from "../../api";
import { messages } from "../../i18n";
export { figuresHint } from "./common";

/** Light mode's word for what it doesn't check itself (read at call time,
 * so it follows the language showing). */
export function notChecked(): string {
  return messages().soon.explorer.notChecked;
}

/** A block's source cell: the proof it carries, or why it isn't shown. */
export function sourceText(block: ExplorerBlock, light: boolean): string {
  return block.source ?? (light ? notChecked() : "—");
}

/** The staker votes cell: "4 / 5 approve", or "—" while none were carried. */
export function votesText(block: ExplorerBlock, light: boolean): string {
  if (block.votes) return messages().soon.explorer.votesApprove(block.votes.approve, block.votes.of);
  return light ? notChecked() : "—";
}
