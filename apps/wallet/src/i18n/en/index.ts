import { common } from "./common";
import { main } from "./main";
import { chat } from "./chat";
import { settings } from "./settings";
import { coins } from "./coins";
import { setup } from "./setup";
import { earn } from "./earn";
import { tools } from "./tools";
import { soon } from "./soon";

/**
 * The English catalog, the reference for every language. One namespace per
 * group of screens, so each can be worked on without touching the others.
 */
export const en = { common, main, chat, settings, coins, setup, earn, tools, soon };

/** Every catalog's shape: the same keys, the same function arguments. */
export type Messages = typeof en;
