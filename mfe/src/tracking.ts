import { html, css, nothing } from 'lit';
import { ApiError, FINISHED, STATUS_LABELS, formatTime, type Delivery, type Outcome } from './api';
import { DeliveryElement } from './base';
import { shared } from './styles';

const POLL_MS = 10_000;

/** `<awesome-delivery-tracking order-id="17">`: one order's delivery, timeline and test controls. */
export class DeliveryTracking extends DeliveryElement {
  static properties = {
    ...DeliveryElement.properties,
    orderId: { type: String, attribute: 'order-id' },
    delivery: { state: true },
    message: { state: true },
    error: { state: true },
    busy: { state: true },
    loading: { state: true },
  };

  static styles = [
    shared,
    css`
      header {
        display: flex;
        justify-content: space-between;
        gap: 16px;
        flex-wrap: wrap;
        align-items: flex-start;
      }
      .code {
        font-family: ui-monospace, monospace;
        font-size: 1.1rem;
      }
      ol {
        list-style: none;
        padding: 0;
        margin: 16px 0 0;
        border-left: 2px solid var(--border);
      }
      li {
        position: relative;
        padding: 0 0 14px 18px;
      }
      li::before {
        content: '';
        position: absolute;
        left: -6px;
        top: 4px;
        width: 10px;
        height: 10px;
        border-radius: 50%;
        background: var(--accent);
      }
      .controls {
        display: flex;
        flex-wrap: wrap;
        gap: 8px;
        align-items: center;
        margin-top: 16px;
        padding-top: 16px;
        border-top: 1px dashed var(--border);
      }
    `,
  ];

  orderId = '';
  delivery: Delivery | null = null;
  message = '';
  error = '';
  busy = false;
  loading = true;
  private timer: ReturnType<typeof setInterval> | undefined;

  connectedCallback() {
    super.connectedCallback();
    void this.reload();
    this.timer = setInterval(() => {
      if (this.delivery && !FINISHED.includes(this.delivery.status) && !this.busy) void this.reload();
    }, POLL_MS);
  }

  disconnectedCallback() {
    super.disconnectedCallback();
    clearInterval(this.timer);
  }

  updated(changed: Map<string, unknown>) {
    if (changed.has('orderId') && changed.get('orderId') !== undefined) void this.reload();
  }

  async reload() {
    if (!this.orderId) return;
    try {
      this.delivery = await this.api.byOrder(this.orderId);
      this.message = '';
    } catch (error) {
      this.delivery = null;
      this.message =
        error instanceof ApiError && error.status === 404
          ? 'No delivery for this order. A delivery is booked when the order is paid; a cancelled order never gets one.'
          : this.failure(error);
    } finally {
      this.loading = false;
    }
  }

  private async act(action: (id: number) => Promise<Delivery>) {
    if (!this.delivery) return;
    this.busy = true;
    this.error = '';
    try {
      this.delivery = await action(this.delivery.id);
    } catch (error) {
      this.error = this.failure(error);
    } finally {
      this.busy = false;
    }
  }

  private script(outcome: Outcome) {
    return this.act((id) => this.api.script(id, [outcome]));
  }

  render() {
    if (this.loading) return html`<div class="card muted" data-testid="delivery-loading">Loading delivery…</div>`;
    if (!this.delivery) {
      return html`<div class="card" data-testid="delivery-empty"><p class="muted">${this.message}</p></div>`;
    }
    const d = this.delivery;
    const finished = FINISHED.includes(d.status);
    return html`
      <section class="card" data-testid="delivery-tracking">
        <header>
          <div>
            <h2>Delivery</h2>
            <div class="code" data-testid="delivery-tracking-code">${d.trackingCode}</div>
            ${d.destination?.city ? html`<div class="muted">To ${d.destination.city}</div>` : nothing}
          </div>
          <div>
            <span class="badge" data-status=${d.status} data-testid="delivery-status">${STATUS_LABELS[d.status]}</span>
            <div class="muted" data-testid="delivery-attempts">Attempts: ${d.attempts} of ${d.maxAttempts}</div>
            ${d.estimatedDelivery
              ? html`<div class="muted" data-testid="delivery-estimate">Estimated delivery: ${formatTime(d.estimatedDelivery)}</div>`
              : nothing}
          </div>
        </header>
        ${d.discrepancy
          ? html`<div class="warning" data-testid="delivery-discrepancy">
              The shop reports this order as delivered, but the courier returned the parcel.
            </div>`
          : nothing}
        <ol data-testid="delivery-timeline">
          ${[...d.events].reverse().map(
            (e) => html`<li data-testid="delivery-event">
              <strong>${e.description}</strong>
              <div class="muted">${e.location} · ${formatTime(e.occurredAt)} · ${e.actor}</div>
            </li>`,
          )}
        </ol>
        ${finished
          ? nothing
          : html`<div class="controls" data-testid="delivery-controls">
              <span class="muted">Test controls:</span>
              <button class="primary" data-testid="delivery-advance" ?disabled=${this.busy || d.status === 'BOOKED'}
                @click=${() => this.act((id) => this.api.advance(id))}>Advance one step</button>
              <button data-testid="delivery-script-deliver" ?disabled=${this.busy} @click=${() => this.script('DELIVER')}>
                Next attempt succeeds</button>
              <button data-testid="delivery-script-fail" ?disabled=${this.busy} @click=${() => this.script('FAIL')}>
                Next attempt fails</button>
              <button data-testid="delivery-pause" ?disabled=${this.busy}
                @click=${() => this.act((id) => this.api.pause(id, !d.paused))}>${d.paused ? 'Resume courier' : 'Pause courier'}</button>
              ${d.scripted.length
                ? html`<span class="muted" data-testid="delivery-scripted">Scripted: ${d.scripted.join(', ')}</span>`
                : nothing}
            </div>`}
        ${this.error ? html`<p class="error" role="alert" data-testid="delivery-error">${this.error}</p>` : nothing}
      </section>
    `;
  }
}
