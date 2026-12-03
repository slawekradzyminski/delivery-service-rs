// Planted defects for manual-testing training. delivery-service-rs switches them on by
// prepending `globalThis.__DELIVERY_BUG_MODE__ = true;` to remote.js when APP_BUG_MODE is on.

export type BugId = 'B49';

export function bugOn(_id: BugId): boolean {
  return (globalThis as { __DELIVERY_BUG_MODE__?: unknown }).__DELIVERY_BUG_MODE__ === true;
}
