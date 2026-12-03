// The delivery-service REST API as the components use it. The shell passes the base URL
// (same origin by default) and a function that returns the current access token.

import { bugOn } from './bugMode';

export type Status =
  | 'BOOKED'
  | 'PACKED'
  | 'IN_TRANSIT'
  | 'OUT_FOR_DELIVERY'
  | 'FAILED_ATTEMPT'
  | 'RETURNING'
  | 'DELIVERED'
  | 'RETURNED'
  | 'CANCELLED';

export type Outcome = 'DELIVER' | 'FAIL';

export interface TimelineEntry {
  status: Status;
  location: string;
  description: string;
  actor: 'courier' | 'shop' | 'tester';
  occurredAt: string;
}

export interface Delivery {
  id: number;
  orderId?: number;
  username?: string;
  trackingCode: string;
  status: Status;
  attempts: number;
  maxAttempts: number;
  destination?: { city: string | null; zipCode: string | null; country: string | null } | null;
  paused: boolean;
  scripted: Outcome[];
  discrepancy: boolean;
  nextStepAt: string | null;
  estimatedDelivery: string | null;
  createdAt: string;
  updatedAt: string;
  events: TimelineEntry[];
}

export interface Page<T> {
  content: T[];
  page: number;
  size: number;
  totalElements: number;
  totalPages: number;
}

export class ApiError extends Error {
  constructor(
    public readonly status: number,
    message: string,
  ) {
    super(message);
  }
}

export type TokenProvider = () => string | null | undefined;

export class DeliveryApi {
  constructor(
    private readonly baseUrl: string,
    private readonly token: TokenProvider,
  ) {}

  private async call<T>(method: string, path: string, body?: unknown): Promise<T> {
    const headers: Record<string, string> = { Accept: 'application/json' };
    const token = this.token();
    if (token) headers.Authorization = `Bearer ${token}`;
    if (body !== undefined) headers['Content-Type'] = 'application/json';
    let response: Response;
    try {
      response = await fetch(`${this.baseUrl.replace(/\/+$/, '')}${path}`, {
        method,
        headers,
        body: body === undefined ? undefined : JSON.stringify(body),
      });
    } catch {
      throw new ApiError(0, 'Delivery service unreachable');
    }
    const text = await response.text();
    const json = text ? safeJson(text) : undefined;
    if (!response.ok) {
      const message =
        json && typeof json === 'object' && 'message' in json
          ? String((json as { message: unknown }).message)
          : `Request failed (${response.status})`;
      throw new ApiError(response.status, message);
    }
    return json as T;
  }

  byOrder(orderId: string): Promise<Delivery> {
    return this.call('GET', `/api/v1/orders/${encodeURIComponent(orderId)}/delivery`);
  }

  list(params: { status?: string; page?: number; size?: number }): Promise<Page<Delivery>> {
    const query = new URLSearchParams();
    if (params.status) query.set('status', params.status);
    query.set('page', String(params.page ?? 0));
    query.set('size', String(params.size ?? 20));
    return this.call('GET', `/api/v1/deliveries?${query}`);
  }

  advance(id: number): Promise<Delivery> {
    return this.call('POST', `/api/v1/deliveries/${id}/courier/advance`);
  }

  script(id: number, attempts: Outcome[]): Promise<Delivery> {
    return this.call('PUT', `/api/v1/deliveries/${id}/courier/script`, { attempts });
  }

  pause(id: number, paused: boolean): Promise<Delivery> {
    return this.call('PUT', `/api/v1/deliveries/${id}/courier/paused`, { paused });
  }
}

function safeJson(text: string): unknown {
  try {
    return JSON.parse(text);
  } catch {
    return undefined;
  }
}

export const STATUS_LABELS: Record<Status, string> = {
  BOOKED: 'Booked',
  PACKED: 'Packed',
  IN_TRANSIT: 'In transit',
  OUT_FOR_DELIVERY: 'Out for delivery',
  FAILED_ATTEMPT: 'Delivery attempt failed',
  RETURNING: 'Returning to sender',
  DELIVERED: 'Delivered',
  RETURNED: 'Returned to sender',
  CANCELLED: 'Cancelled',
};

export const FINISHED: Status[] = ['DELIVERED', 'RETURNED', 'CANCELLED'];

export function formatTime(iso: string | null | undefined): string {
  if (!iso) return '';
  const date = new Date(iso);
  // Bug mode B49.
  if (bugOn('B49')) {
    return Number.isNaN(date.getTime())
      ? iso
      : date.toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' }) + ' UTC';
  }
  return Number.isNaN(date.getTime())
    ? iso
    : date.toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short', timeZone: 'UTC' }) + ' UTC';
}
