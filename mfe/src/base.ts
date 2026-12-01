import { LitElement } from 'lit';
import { ApiError, DeliveryApi, type TokenProvider } from './api';

/**
 * Shared shell contract (v1) of the delivery elements:
 * - property `apiBaseUrl` (default: the page origin), attribute `api-base-url`;
 * - property `getAccessToken: () => string | null` (default: none, so requests are anonymous);
 * - event `delivery:unauthorized` (bubbles, composed) on a 401, after which the shell
 *   refreshes its session and calls `reload()`;
 * - event `delivery:navigate` with `detail.path` for in-app links.
 */
export class DeliveryElement extends LitElement {
  static properties = {
    apiBaseUrl: { type: String, attribute: 'api-base-url' },
    getAccessToken: { attribute: false },
  };

  apiBaseUrl = '';
  getAccessToken: TokenProvider = () => null;

  protected get api(): DeliveryApi {
    const base = this.apiBaseUrl || (typeof window === 'undefined' ? '' : window.location.origin);
    return new DeliveryApi(base, () => this.getAccessToken?.());
  }

  /** The message to show for a failed request; announces a 401 to the shell. */
  protected failure(error: unknown): string {
    if (error instanceof ApiError) {
      if (error.status === 401) {
        this.dispatchEvent(new CustomEvent('delivery:unauthorized', { bubbles: true, composed: true }));
        return 'Your session has expired. Please sign in again.';
      }
      return error.message;
    }
    return 'Something went wrong';
  }

  protected navigate(path: string) {
    this.dispatchEvent(
      new CustomEvent('delivery:navigate', { detail: { path }, bubbles: true, composed: true }),
    );
  }

  /** Reloads the data (after the shell refreshed the session). */
  reload(): Promise<void> {
    return Promise.resolve();
  }
}
