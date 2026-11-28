// WebDriver's FedCM commands (https://w3c-fedid.github.io/FedCM/#automation) through the CDP `FedCm` domain, the way
// chromedriver does them: the domain's `dialogShown` event says what dialog a FedCM request shows (its type, title
// and accounts), and the commands answer it (`selectAccount`, `clickDialogButton`, `dismissDialog`).
// get_fedcm_dialog_type, get_fedcm_dialog_title, get_fedcm_account_list, select_fedcm_account,
// click_fedcm_dialog_button, cancel_fedcm_dialog, set_fedcm_delay_enabled, reset_fedcm_cooldown.
// A command that needs the dialog before one is showing fails with "no such alert" (WebDriver's error, which the
// tests' helpers wait out).

// The page's view of its dialog: kept from the events of its CDP session, which is enabled on first use.
async function dialogOf(ctx) {
  const st = ctx.state('fedcm', () => ({ dialog: null, attached: null }));
  if (!st.attached) {
    st.attached = (async () => {
      const session = await ctx.session();
      session.on('FedCm.dialogShown', (e) => { st.dialog = e; });
      session.on('FedCm.dialogClosed', (e) => { if (st.dialog?.dialogId === e.dialogId) st.dialog = null; });
      await session.send('FedCm.enable', {});
    })();
  }
  await st.attached;
  return st;
}

async function showing(ctx) {
  const st = await dialogOf(ctx);
  if (!st.dialog) throw new Error('no such alert');
  return st;
}

// The engine answered: the dialog is over (its `dialogClosed` event follows, after this reply).
async function answer(ctx, method, params) {
  const st = await showing(ctx);
  await (await ctx.session()).send(method, { dialogId: st.dialog.dialogId, ...params });
  st.dialog = null;
}

const BUTTONS = ['ConfirmIdpLoginContinue', 'ErrorGotIt', 'ErrorMoreDetails'];

export const commands = {
  async get_fedcm_dialog_type(ctx) {
    return (await showing(ctx)).dialog.dialogType;
  },
  async get_fedcm_dialog_title(ctx) {
    const { dialog } = await showing(ctx);
    return dialog.subtitle ? { title: dialog.title, subtitle: dialog.subtitle } : { title: dialog.title };
  },
  async get_fedcm_account_list(ctx) {
    return (await showing(ctx)).dialog.accounts;
  },
  async select_fedcm_account(ctx, [accountIndex]) {
    if (!Number.isInteger(accountIndex) || accountIndex < 0) throw new Error('invalid argument: accountIndex must be a non-negative integer');
    await answer(ctx, 'FedCm.selectAccount', { accountIndex });
  },
  async click_fedcm_dialog_button(ctx, [dialogButton]) {
    if (!BUTTONS.includes(dialogButton)) throw new Error(`invalid argument: unknown dialog button ${dialogButton}`);
    await answer(ctx, 'FedCm.clickDialogButton', { dialogButton });
  },
  async cancel_fedcm_dialog(ctx) {
    await answer(ctx, 'FedCm.dismissDialog', { triggerCooldown: true });
  },
  // `enabled`: whether a rejection the user could not see the reason for is delayed (the specification's, off in tests).
  async set_fedcm_delay_enabled(ctx, [enabled]) {
    if (typeof enabled !== 'boolean') throw new Error('invalid argument: enabled must be a boolean');
    await dialogOf(ctx);
    await (await ctx.session()).send('FedCm.enable', { disableRejectionDelay: !enabled });
  },
  async reset_fedcm_cooldown(ctx) {
    await dialogOf(ctx);
    await (await ctx.session()).send('FedCm.resetCooldown');
  },
};
