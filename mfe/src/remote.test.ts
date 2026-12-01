import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import './remote';
import type { DeliveryList } from './list';
import type { DeliveryTracking } from './tracking';

const delivery = (overrides: Record<string, unknown> = {}) => ({
  id: 5,
  orderId: 17,
  username: 'client',
  trackingCode: 'AWX0000000017',
  status: 'IN_TRANSIT',
  attempts: 0,
  maxAttempts: 2,
  destination: { city: 'Kraków', zipCode: null, country: null },
  paused: false,
  scripted: [],
  discrepancy: false,
  nextStepAt: '2026-12-01T10:01:00Z',
  estimatedDelivery: '2026-12-01T10:02:00Z',
  createdAt: '2026-12-01T10:00:00Z',
  updatedAt: '2026-12-01T10:00:00Z',
  events: [
    { status: 'BOOKED', location: 'Awesome Express', description: 'Delivery booked', actor: 'shop', occurredAt: '2026-12-01T10:00:00Z' },
    { status: 'IN_TRANSIT', location: 'Central sorting hub', description: 'Parcel sorted and in transit', actor: 'courier', occurredAt: '2026-12-01T10:01:00Z' },
  ],
  ...overrides,
});

const reply = (status: number, body: unknown) =>
  Promise.resolve(new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } }));

let fetchMock: ReturnType<typeof vi.fn>;

beforeEach(() => {
  fetchMock = vi.fn();
  vi.stubGlobal('fetch', fetchMock);
});

afterEach(() => {
  document.body.innerHTML = '';
  vi.unstubAllGlobals();
});

async function mount<T extends HTMLElement>(tag: string, setup: (el: T) => void): Promise<T> {
  const el = document.createElement(tag) as T;
  setup(el);
  document.body.appendChild(el);
  for (let i = 0; i < 5; i++) {
    await new Promise((r) => setTimeout(r, 0));
    await (el as unknown as { updateComplete: Promise<unknown> }).updateComplete;
  }
  return el;
}

const q = (el: HTMLElement, id: string) => el.shadowRoot!.querySelector(`[data-testid="${id}"]`) as HTMLElement | null;

describe('awesome-delivery-tracking', () => {
  it('shows the delivery with its newest event first and sends the token', async () => {
    fetchMock.mockReturnValueOnce(reply(200, delivery()));
    const el = await mount<DeliveryTracking>('awesome-delivery-tracking', (e) => {
      e.orderId = '17';
      e.apiBaseUrl = 'http://shop.test/';
      e.getAccessToken = () => 'jwt';
    });
    expect(fetchMock).toHaveBeenCalledWith('http://shop.test/api/v1/orders/17/delivery', expect.objectContaining({ method: 'GET' }));
    expect(fetchMock.mock.calls[0][1].headers.Authorization).toBe('Bearer jwt');
    expect(q(el, 'delivery-tracking-code')!.textContent).toBe('AWX0000000017');
    expect(q(el, 'delivery-status')!.textContent).toBe('In transit');
    expect(q(el, 'delivery-estimate')).not.toBeNull();
    const events = el.shadowRoot!.querySelectorAll('[data-testid="delivery-event"]');
    expect(events[0].textContent).toContain('Parcel sorted and in transit');
  });

  it('explains a missing delivery', async () => {
    fetchMock.mockReturnValueOnce(reply(404, { message: 'Delivery not found' }));
    const el = await mount<DeliveryTracking>('awesome-delivery-tracking', (e) => (e.orderId = '3'));
    expect(q(el, 'delivery-empty')!.textContent).toContain('booked as soon as the order is paid');
  });

  it('announces an expired session to the shell', async () => {
    fetchMock.mockReturnValueOnce(reply(401, { message: 'Invalid or expired token' }));
    const seen = vi.fn();
    document.addEventListener('delivery:unauthorized', seen);
    const el = await mount<DeliveryTracking>('awesome-delivery-tracking', (e) => (e.orderId = '3'));
    expect(seen).toHaveBeenCalledOnce();
    expect(q(el, 'delivery-empty')!.textContent).toContain('sign in again');
    document.removeEventListener('delivery:unauthorized', seen);
  });

  it('advances, scripts and pauses through the API and shows refusals', async () => {
    fetchMock.mockReturnValueOnce(reply(200, delivery()));
    const el = await mount<DeliveryTracking>('awesome-delivery-tracking', (e) => (e.orderId = '17'));

    fetchMock.mockReturnValueOnce(reply(200, delivery({ status: 'OUT_FOR_DELIVERY' })));
    q(el, 'delivery-advance')!.click();
    await new Promise((r) => setTimeout(r, 0));
    await el.updateComplete;
    expect(fetchMock.mock.calls[1][0]).toContain('/api/v1/deliveries/5/courier/advance');
    expect(q(el, 'delivery-status')!.textContent).toBe('Out for delivery');

    fetchMock.mockReturnValueOnce(reply(200, delivery({ status: 'OUT_FOR_DELIVERY', scripted: ['FAIL'] })));
    q(el, 'delivery-script-fail')!.click();
    await new Promise((r) => setTimeout(r, 0));
    await el.updateComplete;
    expect(JSON.parse(fetchMock.mock.calls[2][1].body)).toEqual({ attempts: ['FAIL'] });
    expect(q(el, 'delivery-scripted')!.textContent).toContain('FAIL');

    fetchMock.mockReturnValueOnce(reply(409, { message: 'Delivery is finished' }));
    q(el, 'delivery-pause')!.click();
    await new Promise((r) => setTimeout(r, 0));
    await el.updateComplete;
    expect(JSON.parse(fetchMock.mock.calls[3][1].body)).toEqual({ paused: true });
    expect(q(el, 'delivery-error')!.textContent).toBe('Delivery is finished');
  });

  it('hides the controls of a finished delivery and flags a disagreement', async () => {
    fetchMock.mockReturnValueOnce(reply(200, delivery({ status: 'RETURNED', discrepancy: true, estimatedDelivery: null })));
    const el = await mount<DeliveryTracking>('awesome-delivery-tracking', (e) => (e.orderId = '17'));
    expect(q(el, 'delivery-controls')).toBeNull();
    expect(q(el, 'delivery-discrepancy')).not.toBeNull();
    expect(q(el, 'delivery-estimate')).toBeNull();
  });

  it('cannot advance a delivery the warehouse has not handed over', async () => {
    fetchMock.mockReturnValueOnce(reply(200, delivery({ status: 'BOOKED' })));
    const el = await mount<DeliveryTracking>('awesome-delivery-tracking', (e) => (e.orderId = '17'));
    expect((q(el, 'delivery-advance') as HTMLButtonElement).disabled).toBe(true);
  });
});

describe('awesome-delivery-list', () => {
  const page = (content: unknown[]) => ({ content, page: 0, size: 20, totalElements: content.length, totalPages: 1 });

  it('lists, filters and links to an order', async () => {
    fetchMock.mockReturnValueOnce(reply(200, page([delivery(), delivery({ id: 6, orderId: 18, status: 'DELIVERED' })])));
    const el = await mount<DeliveryList>('awesome-delivery-list', () => {});
    expect(el.shadowRoot!.querySelectorAll('[data-testid="delivery-row"]')).toHaveLength(2);
    expect(el.shadowRoot!.querySelectorAll('[data-testid="delivery-row-advance"]')).toHaveLength(1);

    const navigated = vi.fn();
    el.addEventListener('delivery:navigate', (e) => navigated((e as CustomEvent).detail.path));
    q(el, 'delivery-row-order')!.click();
    expect(navigated).toHaveBeenCalledWith('/orders/17/delivery');

    fetchMock.mockReturnValueOnce(reply(200, page([])));
    const select = q(el, 'delivery-list-status') as HTMLSelectElement;
    select.value = 'RETURNED';
    select.dispatchEvent(new Event('change'));
    await new Promise((r) => setTimeout(r, 0));
    await el.updateComplete;
    expect(fetchMock.mock.calls[1][0]).toContain('status=RETURNED');
    expect(q(el, 'delivery-list-empty')).not.toBeNull();
  });

  it('shows a refusal', async () => {
    fetchMock.mockReturnValueOnce(reply(403, { message: 'Access denied' }));
    const el = await mount<DeliveryList>('awesome-delivery-list', () => {});
    expect(q(el, 'delivery-list-error')!.textContent).toBe('Access denied');
  });
});
