// Entry of the micro-frontend (/mfe/delivery/remote.js). Importing it defines the elements;
// a second import (another page, a hot reload) is harmless.
import { DeliveryList } from './list';
import { DeliveryTracking } from './tracking';

export const VERSION = '1';

export function define(registry: CustomElementRegistry = customElements) {
  if (!registry.get('awesome-delivery-tracking')) registry.define('awesome-delivery-tracking', DeliveryTracking);
  if (!registry.get('awesome-delivery-list')) registry.define('awesome-delivery-list', DeliveryList);
}

define();

export { DeliveryList, DeliveryTracking };
