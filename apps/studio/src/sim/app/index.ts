/**
 * The simulated app "Acme web": the one way the demo app is drawn and exercised.
 * This entry is pure (no React): use it from the store, the test runner and unit tests.
 * The React side (<AppFrame>, nodeAt, nodeRect) is in ./view.
 */
export { dispatch, initialMoment, isPending, layers, linksOf, settle, statesFor } from './core';
export type { AppEvent, AppLink, LayerNode } from './core';
export { byRole, fieldOf, findAll, nameOf, regionOf, textOf, walk } from './el';
export type { Act, El, ElRole } from './el';
export { CONTRACT_NODE_IDS, EXTRA_NODE_FILES, EXTRA_NODES, HOME_NODES, NODE_IDS, nodeDefaults, nodeMeta, nodeProps, nodesOf } from './nodes';
export type { FieldDef, NodeKind, NodeMeta } from './nodes';
export { BLANK, call, money, ONBOARDING_STEPS, orderOf, render, SCREEN_ROUTES, userOf } from './screens';
export type { App, Order, Rows } from './screens';
