// Stoke Forms — Opt-in progressive enhancement (< 4 KB gzipped, zero dependencies).
// Adds: static-export token hydration, live show_when/hide_when conditions, Precognition
// blur validation, file dropzone previews, international phone country codes, Altcha PoW,
// and progressive AJAX submit while staying 100% functional without JavaScript.

type Cond = Record<string, unknown>;

const PHONE_CODES: ReadonlyArray<readonly [string, string]> = [
    ['US', '+1'],
    ['GB', '+44'],
    ['CA', '+1'],
    ['DE', '+49'],
    ['FR', '+33'],
    ['ES', '+34'],
    ['IT', '+39'],
    ['NL', '+31'],
    ['AU', '+61'],
    ['JP', '+81'],
];

function isTruthy(v: unknown): boolean {
    if (v === null || v === undefined || v === false || v === '') return false;
    if (Array.isArray(v)) return v.length > 0;
    return true;
}

function evalCond(c: Cond | null, vals: Record<string, unknown>): boolean {
    if (!c || typeof c !== 'object') return true;
    const eq = c.equals as { field: string; value: unknown } | undefined;
    if (eq) return vals[eq.field] === eq.value || String(vals[eq.field] ?? '') === String(eq.value ?? '');
    const neq = c.not_equals as { field: string; value: unknown } | undefined;
    if (neq) return vals[neq.field] !== neq.value && String(vals[neq.field] ?? '') !== String(neq.value ?? '');
    const inc = c.in as { field: string; values: unknown[] } | undefined;
    if (inc) {
        const cur = vals[inc.field];
        const list = Array.isArray(cur) ? cur : [cur];
        return list.some((x) => inc.values.some((v) => v === x || String(v) === String(x)));
    }
    if (typeof c.truthy === 'string') return isTruthy(vals[c.truthy]);
    if (typeof c.falsy === 'string') return !isTruthy(vals[c.falsy]);
    if (Array.isArray(c.all)) return (c.all as Cond[]).every((sub) => evalCond(sub, vals));
    if (Array.isArray(c.any)) return (c.any as Cond[]).some((sub) => evalCond(sub, vals));
    return true;
}

function collectValues(form: HTMLFormElement): Record<string, unknown> {
    const out: Record<string, unknown> = {};
    const fd = new FormData(form);
    for (const [rawKey, rawVal] of fd.entries()) {
        if (rawVal instanceof File) {
            if (rawVal.name) out[rawKey.replace(/\[\]$/, '')] = rawVal.name;
            continue;
        }
        const k = rawKey.replace(/\[\]$/, '');
        if (rawKey.endsWith('[]')) {
            const arr = Array.isArray(out[k]) ? (out[k] as string[]) : [];
            arr.push(rawVal);
            out[k] = arr;
        } else {
            out[k] = rawVal;
        }
    }
    form.querySelectorAll<HTMLInputElement>('input[type="checkbox"]').forEach((cb) => {
        if (!cb.name.endsWith('[]')) out[cb.name] = cb.checked;
    });
    return out;
}

function setFieldError(form: HTMLFormElement, field: string, msg: string | null): void {
    const wrap = form.querySelector<HTMLElement>(`[data-stoke-field="${CSS.escape(field)}"]`);
    if (!wrap) return;
    const errEl = wrap.querySelector<HTMLElement>('.stoke-field-error');
    const input = wrap.querySelector<HTMLElement>('input, textarea, select');
    if (msg) {
        wrap.classList.add('stoke-field--error');
        input?.setAttribute('aria-invalid', 'true');
        if (errEl) {
            errEl.textContent = msg;
            errEl.hidden = false;
        }
    } else {
        wrap.classList.remove('stoke-field--error');
        input?.removeAttribute('aria-invalid');
        if (errEl) {
            errEl.textContent = '';
            errEl.hidden = true;
        }
    }
}

function setBanner(form: HTMLFormElement, kind: 'success' | 'error' | null, msg: string): void {
    const banner = form.querySelector<HTMLElement>('.stoke-form-banner');
    if (!banner) return;
    banner.classList.remove('stoke-form-banner--error', 'stoke-form-banner--success');
    if (!kind || !msg) {
        banner.hidden = true;
        banner.textContent = '';
        return;
    }
    banner.classList.add(kind === 'error' ? 'stoke-form-banner--error' : 'stoke-form-banner--success');
    banner.setAttribute('role', kind === 'error' ? 'alert' : 'status');
    banner.textContent = msg;
    banner.hidden = false;
}

async function solveAltcha(container: HTMLElement): Promise<void> {
    const raw = container.dataset.stokeAltchaChallenge;
    const hidden = container.querySelector<HTMLInputElement>('input[name="altcha"]');
    if (!raw || !hidden || hidden.value || !crypto?.subtle) return;
    try {
        const ch = JSON.parse(raw) as { algorithm: string; challenge: string; maxnumber: number; salt: string; signature: string };
        const enc = new TextEncoder();
        for (let n = 0; n <= (ch.maxnumber || 25000); n++) {
            const buf = await crypto.subtle.digest('SHA-256', enc.encode(ch.salt + String(n)));
            const hex = Array.from(new Uint8Array(buf), (b) => b.toString(16).padStart(2, '0')).join('');
            if (hex === ch.challenge) {
                hidden.value = btoa(JSON.stringify({ ...ch, number: n }));
                return;
            }
        }
    } catch {
        // Fail closed on server if challenge fails.
    }
}

function enhanceForm(form: HTMLFormElement): void {
    if (form.dataset.stokeEnhanced === '1') return;
    form.dataset.stokeEnhanced = '1';

    // 1. Lazy token hydration (for static-exported / edge-cached pages).
    const sigInput = form.querySelector<HTMLInputElement>('input[name="_stoke_form_sig"]');
    const tokenUrl = form.dataset.stokeTokenUrl;
    if (sigInput && !sigInput.value && tokenUrl) {
        fetch(tokenUrl, { headers: { Accept: 'application/json' }, credentials: 'same-origin' })
            .then((r) => (r.ok ? r.json() : null))
            .then((data: { token?: string; captcha?: { altcha_challenge?: unknown } } | null) => {
                if (data?.token) sigInput.value = data.token;
                const altEl = form.querySelector<HTMLElement>('[data-stoke-captcha="altcha"]');
                if (altEl && data?.captcha?.altcha_challenge) {
                    altEl.dataset.stokeAltchaChallenge = JSON.stringify(data.captcha.altcha_challenge);
                    void solveAltcha(altEl);
                }
            })
            .catch(() => {});
    }

    // 2. Solve embedded Altcha challenge proactively if present.
    const altEl = form.querySelector<HTMLElement>('[data-stoke-captcha="altcha"]');
    if (altEl?.dataset.stokeAltchaChallenge) void solveAltcha(altEl);

    // 3. Live show_when / hide_when conditions.
    const syncConditions = (): void => {
        const vals = collectValues(form);
        form.querySelectorAll<HTMLElement>('[data-stoke-show-when], [data-stoke-hide-when]').forEach((el) => {
            let visible = true;
            try {
                if (el.dataset.stokeShowWhen) visible = evalCond(JSON.parse(el.dataset.stokeShowWhen), vals);
                if (visible && el.dataset.stokeHideWhen) visible = !evalCond(JSON.parse(el.dataset.stokeHideWhen), vals);
            } catch {
                visible = true;
            }
            el.hidden = !visible;
            el.querySelectorAll<HTMLInputElement | HTMLTextAreaElement | HTMLSelectElement>('input,textarea,select').forEach((inp) => {
                inp.disabled = !visible;
            });
        });
    };
    syncConditions();
    form.addEventListener('input', syncConditions);
    form.addEventListener('change', syncConditions);

    // 4. File dropzone filename preview.
    form.querySelectorAll<HTMLElement>('[data-stoke-dropzone="true"]').forEach((zone) => {
        const inp = zone.querySelector<HTMLInputElement>('input[type="file"]');
        const sub = zone.querySelector<HTMLElement>('.stoke-dropzone-sub');
        if (!inp || !sub) return;
        inp.addEventListener('change', () => {
            const list = inp.files ? Array.from(inp.files).map((f) => f.name) : [];
            sub.textContent = list.length ? list.join(', ') : 'or drop it here';
        });
    });

    // 5. Optional international phone country-code selector.
    form.querySelectorAll<HTMLInputElement>('input[data-stoke-phone="true"]').forEach((inp) => {
        const def = (inp.dataset.defaultCountry || 'US').toUpperCase();
        const sel = document.createElement('select');
        sel.className = 'stoke-select stoke-phone-cc';
        sel.setAttribute('aria-label', 'Country code');
        for (const [iso, dial] of PHONE_CODES) {
            const opt = document.createElement('option');
            opt.value = dial;
            opt.textContent = `${iso} ${dial}`;
            if (iso === def) opt.selected = true;
            sel.appendChild(opt);
        }
        sel.addEventListener('change', () => {
            if (!inp.value.trim().startsWith('+')) inp.value = `${sel.value} ${inp.value.trim()}`.trim();
        });
        inp.parentElement?.insertBefore(sel, inp);
    });

    // 6. Precognition blur validation (`Precognition: true`).
    form.addEventListener(
        'blur',
        (ev) => {
            const target = ev.target;
            if (!(target instanceof HTMLInputElement || target instanceof HTMLTextAreaElement || target instanceof HTMLSelectElement)) return;
            if (!target.name || target.type === 'hidden' || target.type === 'file') return;
            const fieldName = target.name.replace(/\[\]$/, '');
            const payload = collectValues(form);
            fetch(form.action, {
                method: 'POST',
                headers: {
                    Accept: 'application/json',
                    'Content-Type': 'application/json',
                    Precognition: 'true',
                    'Precognition-Validate-Only': fieldName,
                },
                body: JSON.stringify(payload),
                credentials: 'same-origin',
            })
                .then(async (r) => {
                    if (r.status === 204) {
                        setFieldError(form, fieldName, null);
                    } else if (r.status === 422) {
                        const body = (await r.json()) as { errors?: Record<string, string[]> };
                        setFieldError(form, fieldName, body.errors?.[fieldName]?.[0] ?? null);
                    }
                })
                .catch(() => {});
        },
        true,
    );

    // 7. Progressive AJAX submit.
    form.addEventListener('submit', async (ev) => {
        if (form.dataset.stokeFormJs !== 'true') return;
        ev.preventDefault();
        const btn = form.querySelector<HTMLButtonElement>('button[type="submit"]');
        if (btn) btn.disabled = true;
        setBanner(form, null, '');

        try {
            if (altEl?.dataset.stokeAltchaChallenge) await solveAltcha(altEl);
            const hasFiles = form.enctype === 'multipart/form-data';
            const body: BodyInit = hasFiles
                ? new FormData(form)
                : new URLSearchParams(
                      Array.from(new FormData(form).entries()).map(([k, v]) => [k, typeof v === 'string' ? v : v.name]),
                  );

            const res = await fetch(form.action, {
                method: 'POST',
                headers: { Accept: 'application/json' },
                body,
                credentials: 'same-origin',
            });
            const data = (await res.json().catch(() => ({}))) as {
                ok?: boolean;
                message?: string;
                redirect_url?: string | null;
                errors?: Record<string, string[]>;
            };

            form.querySelectorAll<HTMLElement>('[data-stoke-field]').forEach((el) => {
                const name = el.dataset.stokeField;
                if (name) setFieldError(form, name, null);
            });

            if (res.ok && data.ok) {
                if (data.redirect_url) {
                    window.location.assign(data.redirect_url);
                    return;
                }
                form.reset();
                syncConditions();
                setBanner(form, 'success', data.message || 'Submission received.');
            } else {
                if (data.errors) {
                    for (const [field, msgs] of Object.entries(data.errors)) {
                        if (msgs[0]) setFieldError(form, field, msgs[0]);
                    }
                }
                setBanner(form, 'error', data.message || 'Please check the form and try again.');
            }
        } catch {
            setBanner(form, 'error', 'Network error while submitting. Please try again.');
        } finally {
            if (btn) btn.disabled = false;
        }
    });
}

function boot(): void {
    document.querySelectorAll<HTMLFormElement>('form[data-stoke-form]').forEach(enhanceForm);
}

if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', boot);
} else {
    boot();
}
