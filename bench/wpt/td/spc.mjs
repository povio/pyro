// WebDriver's Set SPC Transaction Mode (https://w3c.github.io/secure-payment-confirmation/#sctn-automation-set-spc-transaction-mode)
// over CDP's Page.setSPCTransactionMode, as chromedriver does. The mode stands in for the person at the Secure Payment
// Confirmation dialog (a headless browser shows none): the page's PaymentRequest.show() then runs the real transaction
// (icon checks, authenticator assertion, the response or the error the choice makes) and the mode says what "the user"
// chose. It lives in the browser context (pyro-webapi `ContextServices`), so a frame of the page sees it too.

const MODES = ['none', 'autoAccept', 'autoChooseToAuthAnotherWay', 'autoReject', 'autoOptOut'];

export const commands = {
  async set_spc_transaction_mode(ctx, [mode, context]) {
    // The spec's enumeration is matched without regard to case (its examples write "autoaccept").
    const known = MODES.find((m) => m.toLowerCase() === String(mode).toLowerCase());
    if (!known) throw new Error(`invalid argument: unknown transaction mode ${mode}`);
    const page = context ? await ctx.windowPage(context) : ctx.page;
    if (!page) throw new Error('no such window');
    const session = page === ctx.page ? await ctx.session() : await ctx.sessionOf(page);
    await session.send('Page.setSPCTransactionMode', { mode: known });
  },
};
