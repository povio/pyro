// WebDriver's "Set Virtual Wallet Behavior" (https://w3c-fedid.github.io/digital-credentials/#automation): what the
// browser context's virtual wallet does with the next Digital Credentials request, through Pyro's
// `Pyro.setVirtualWalletBehavior` (Chrome carries the command out inside chromedriver and has no CDP method for it).
// "respond" answers a request that names `protocol` with the `response` object, "decline" rejects it, "wait" leaves it
// pending until its signal aborts, "clear" removes the virtual wallet.

const ACTIONS = ['respond', 'decline', 'wait', 'clear'];

export const commands = {
  async set_virtual_wallet_behavior(ctx, [action, protocol, response, context]) {
    if (!ACTIONS.includes(action)) throw new Error(`invalid argument: ${action} is not a virtual wallet action`);
    if (action === 'respond') {
      if (typeof protocol !== 'string' || protocol === '') throw new Error('invalid argument: respond needs the protocol the wallet answers');
      if (response === null || typeof response !== 'object' || Array.isArray(response)) throw new Error('invalid argument: respond needs an object response');
    }
    const page = context ? await ctx.windowPage(context) : ctx.page;
    if (!page) throw new Error('no such window');
    await (await ctx.sessionOf(page)).send('Pyro.setVirtualWalletBehavior', {
      action,
      ...(action === 'respond' ? { protocol, response } : {}),
    });
  },
};
