import { html, css, nothing } from 'lit';
import { STATUS_LABELS, formatTime, type Delivery, type Page, type Status } from './api';
import { DeliveryElement } from './base';
import { shared } from './styles';

/** `<awesome-delivery-list>`: every delivery (admin and warehouse roles), with a filter and paging. */
export class DeliveryList extends DeliveryElement {
  static properties = {
    ...DeliveryElement.properties,
    page: { state: true },
    status: { state: true },
    pageNumber: { state: true },
    error: { state: true },
  };

  static styles = [
    shared,
    css`
      table {
        width: 100%;
        border-collapse: collapse;
        margin-top: 12px;
      }
      th,
      td {
        text-align: left;
        padding: 8px;
        border-bottom: 1px solid var(--border);
        font-size: 0.9rem;
      }
      .toolbar,
      .pager {
        display: flex;
        gap: 8px;
        align-items: center;
        flex-wrap: wrap;
      }
      .pager {
        margin-top: 12px;
      }
      a {
        color: var(--accent);
        cursor: pointer;
      }
    `,
  ];

  page: Page<Delivery> | null = null;
  status = '';
  pageNumber = 0;
  error = '';

  connectedCallback() {
    super.connectedCallback();
    void this.reload();
  }

  async reload() {
    try {
      this.page = await this.api.list({ status: this.status, page: this.pageNumber, size: 20 });
      this.error = '';
    } catch (error) {
      this.error = this.failure(error);
    }
  }

  private async advance(id: number) {
    try {
      await this.api.advance(id);
    } catch (error) {
      this.error = this.failure(error);
      return;
    }
    await this.reload();
  }

  private filter(event: Event) {
    this.status = (event.target as HTMLSelectElement).value;
    this.pageNumber = 0;
    void this.reload();
  }

  private go(delta: number) {
    this.pageNumber += delta;
    void this.reload();
  }

  render() {
    const page = this.page;
    return html`
      <section class="card" data-testid="delivery-list">
        <div class="toolbar">
          <h2>Deliveries</h2>
          <select aria-label="Status" data-testid="delivery-list-status" @change=${this.filter}>
            <option value="">All statuses</option>
            ${(Object.keys(STATUS_LABELS) as Status[]).map(
              (s) => html`<option value=${s} ?selected=${s === this.status}>${STATUS_LABELS[s]}</option>`,
            )}
          </select>
        </div>
        ${this.error ? html`<p class="error" role="alert" data-testid="delivery-list-error">${this.error}</p>` : nothing}
        ${page && page.content.length === 0
          ? html`<p class="muted" data-testid="delivery-list-empty">No deliveries.</p>`
          : nothing}
        ${page && page.content.length
          ? html`<table>
              <thead>
                <tr><th>Tracking code</th><th>Order</th><th>Customer</th><th>Status</th><th>Attempts</th><th>Updated</th><th></th></tr>
              </thead>
              <tbody>
                ${page.content.map(
                  (d) => html`<tr data-testid="delivery-row">
                    <td>${d.trackingCode}</td>
                    <td><a data-testid="delivery-row-order" @click=${() => this.navigate(`/orders/${d.orderId}/delivery`)}>#${d.orderId}</a></td>
                    <td>${d.username}</td>
                    <td><span class="badge" data-status=${d.status}>${STATUS_LABELS[d.status]}</span>${d.discrepancy ? ' ⚠' : ''}</td>
                    <td>${d.attempts}/${d.maxAttempts}</td>
                    <td class="muted">${formatTime(d.updatedAt)}</td>
                    <td>
                      ${['BOOKED', 'DELIVERED', 'RETURNED', 'CANCELLED'].includes(d.status)
                        ? nothing
                        : html`<button data-testid="delivery-row-advance" @click=${() => this.advance(d.id)}>Advance</button>`}
                    </td>
                  </tr>`,
                )}
              </tbody>
            </table>
            <div class="pager">
              <button ?disabled=${this.pageNumber === 0} @click=${() => this.go(-1)}>Previous</button>
              <span class="muted">Page ${page.page + 1} of ${Math.max(page.totalPages, 1)} · ${page.totalElements} deliveries</span>
              <button ?disabled=${page.page + 1 >= page.totalPages} @click=${() => this.go(1)}>Next</button>
            </div>`
          : nothing}
      </section>
    `;
  }
}
