import { css } from 'lit';

// Neutral styles inside the shadow root. The shell can theme them through these custom
// properties, which pierce the shadow boundary.
export const shared = css`
  :host {
    display: block;
    font-family: var(--delivery-font, inherit);
    color: var(--delivery-text, #0f172a);
    --accent: var(--delivery-accent, #2563eb);
    --muted: var(--delivery-muted, #64748b);
    --border: var(--delivery-border, #e2e8f0);
    --surface: var(--delivery-surface, #ffffff);
    --danger: var(--delivery-danger, #b91c1c);
    --ok: var(--delivery-ok, #15803d);
    --warn: var(--delivery-warn, #b45309);
  }
  .card {
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: 12px;
    padding: 20px;
  }
  h2,
  h3 {
    margin: 0 0 8px;
  }
  .muted {
    color: var(--muted);
    font-size: 0.875rem;
  }
  .badge {
    display: inline-block;
    border-radius: 999px;
    padding: 2px 10px;
    font-size: 0.8rem;
    font-weight: 600;
    background: #eff6ff;
    color: var(--accent);
  }
  .badge[data-status='DELIVERED'] {
    background: #f0fdf4;
    color: var(--ok);
  }
  .badge[data-status='FAILED_ATTEMPT'],
  .badge[data-status='RETURNING'],
  .badge[data-status='RETURNED'],
  .badge[data-status='CANCELLED'] {
    background: #fef2f2;
    color: var(--danger);
  }
  button,
  select {
    font: inherit;
    border: 1px solid var(--border);
    background: var(--surface);
    border-radius: 8px;
    padding: 6px 12px;
    cursor: pointer;
  }
  button.primary {
    background: var(--accent);
    border-color: var(--accent);
    color: #fff;
  }
  button:disabled {
    opacity: 0.5;
    cursor: not-allowed;
  }
  .error {
    color: var(--danger);
    font-size: 0.875rem;
  }
  .warning {
    border: 1px solid #fcd34d;
    background: #fffbeb;
    color: var(--warn);
    border-radius: 8px;
    padding: 8px 12px;
    margin: 12px 0;
  }
`;
