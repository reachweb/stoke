// Stoke Forms — Opt-in progressive enhancement (<= 4 KB gzipped, zero dependencies).
// Adds: fresh token/Altcha hydration, live show_when/hide_when conditions, Precognition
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

const CONTROL_SELECTOR = 'input:not([type="hidden"]),textarea,select:not(.stoke-phone-cc)';

function isTruthy(v: unknown): boolean {
    if (v === null || v === undefined || v === false || v === '') return false;
    if (Array.isArray(v)) return v.length > 0;
    if (typeof v === 'object') return Object.keys(v as Record<string, unknown>).length > 0;
    return true;
}

function getPath(vals: Record<string, unknown>, rawPath: string): unknown {
    const path = rawPath.startsWith('root.') ? rawPath.slice(5) : rawPath;
    if (Object.prototype.hasOwnProperty.call(vals, path)) return vals[path];
    let cur: unknown = vals;
    for (const seg of path.split('.')) {
        if (!cur || typeof cur !== 'object' || Array.isArray(cur)) return undefined;
        cur = (cur as Record<string, unknown>)[seg];
    }
    return cur;
}

function eqVal(a: unknown, b: unknown): boolean {
    if (a === b) return true;
    if (a === null || a === undefined || b === null || b === undefined) return false;
    return String(a) === String(b);
}

function evalCond(c: Cond | null | undefined, vals: Record<string, unknown>): boolean {
    if (!c || typeof c !== 'object') return true;
    const eq = c.equals as { field: string; value: unknown } | undefined;
    if (eq) return eqVal(getPath(vals, eq.field), eq.value);
    const neq = c.not_equals as { field: string; value: unknown } | undefined;
    if (neq) return !eqVal(getPath(vals, neq.field), neq.value);
    const inc = c.in as { field: string; values: unknown[] } | undefined;
    if (inc) {
        const cur = getPath(vals, inc.field);
        const list = Array.isArray(cur) ? cur : [cur];
        return list.some((x) => inc.values.some((v) => eqVal(x, v)));
    }
    if (c.truthy !== undefined) {
        const f = typeof c.truthy === 'string' ? c.truthy : (c.truthy as { field?: string })?.field;
        return f ? isTruthy(getPath(vals, f)) : true;
    }
    if (typeof c.falsy === 'string') return !isTruthy(getPath(vals, c.falsy));
    if (c.not && typeof c.not === 'object') return !evalCond(c.not as Cond, vals);
    const allList = Array.isArray(c.all)
        ? (c.all as Cond[])
        : (c.all as { conditions?: Cond[] } | undefined)?.conditions;
    if (Array.isArray(allList)) return allList.every((sub) => evalCond(sub, vals));
    const anyList = Array.isArray(c.any)
        ? (c.any as Cond[])
        : (c.any as { conditions?: Cond[] } | undefined)?.conditions;
    if (Array.isArray(anyList)) return anyList.some((sub) => evalCond(sub, vals));
    return true;
}

function nameToDotPath(raw: string): string {
    return raw.replace(/\[\]$/, '').replace(/\[([^\]]+)\]/g, '.$1');
}

function setNested(root: Record<string, unknown>, dotPath: string, value: unknown, asArray: boolean): void {
    const parts = dotPath.split('.').filter(Boolean);
    if (!parts.length) return;
    let cur = root;
    for (let i = 0; i < parts.length - 1; i++) {
        const k = parts[i];
        if (k === '__proto__' || k === 'constructor' || k === 'prototype') return;
        const next = cur[k];
        if (!next || typeof next !== 'object' || Array.isArray(next)) cur[k] = {};
        cur = cur[k] as Record<string, unknown>;
    }
    const leaf = parts[parts.length - 1];
    if (leaf === '__proto__' || leaf === 'constructor' || leaf === 'prototype') return;
    if (asArray) {
        const arr = Array.isArray(cur[leaf]) ? (cur[leaf] as unknown[]) : [];
        arr.push(value);
        cur[leaf] = arr;
    } else {
        cur[leaf] = value;
    }
}

function collectValues(form: HTMLFormElement): Record<string, unknown> {
    const out: Record<string, unknown> = {};
    const fd = new FormData(form);
    for (const [rawKey, rawVal] of fd.entries()) {
        const isArr = rawKey.endsWith('[]');
        const path = nameToDotPath(rawKey);
        if (rawVal instanceof File) {
            if (rawVal.name) setNested(out, path, rawVal.name, isArr);
            continue;
        }
        setNested(out, path, rawVal, isArr);
    }
    form.querySelectorAll<HTMLInputElement>('input[type="checkbox"]').forEach((cb) => {
        if (!cb.disabled && cb.name && !cb.name.endsWith('[]')) {
            setNested(out, nameToDotPath(cb.name), cb.checked, false);
        }
    });
    return out;
}

function toggleDescribedBy(el: HTMLElement | null, id: string, add: boolean): void {
    if (!el || !id) return;
    const tokens = (el.getAttribute('aria-describedby') || '').split(/\s+/).filter(Boolean);
    const next = add ? (tokens.includes(id) ? tokens : [...tokens, id]) : tokens.filter((t) => t !== id);
    if (next.length) el.setAttribute('aria-describedby', next.join(' '));
    else el.removeAttribute('aria-describedby');
}

function setFieldError(form: HTMLFormElement, field: string, msg: string | null): void {
    const wrap = form.querySelector<HTMLElement>(`[data-stoke-field="${CSS.escape(field)}"]`);
    if (!wrap) return;
    const errEl = wrap.querySelector<HTMLElement>('.stoke-field-error');
    const input = wrap.querySelector<HTMLElement>(CONTROL_SELECTOR);
    if (msg) {
        wrap.classList.add('stoke-field--error');
        input?.setAttribute('aria-invalid', 'true');
        if (errEl) {
            errEl.textContent = msg;
            errEl.hidden = false;
            toggleDescribedBy(input, errEl.id, true);
        }
    } else {
        wrap.classList.remove('stoke-field--error');
        input?.removeAttribute('aria-invalid');
        if (errEl) {
            errEl.textContent = '';
            errEl.hidden = true;
            toggleDescribedBy(input, errEl.id, false);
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

function safeRedirectUrl(raw: string | null | undefined): string | null {
    if (!raw || /[\x00-\x1f\x7f]/.test(raw)) return null;
    try {
        const u = new URL(raw, window.location.origin);
        return u.protocol === 'http:' || u.protocol === 'https:' ? u.href : null;
    } catch {
        return null;
    }
}

async function solveAltcha(container: HTMLElement, force = false): Promise<void> {
    const raw = container.dataset.stokeAltchaChallenge;
    const hidden = container.querySelector<HTMLInputElement>('input[name="altcha"]');
    if (!raw || !hidden || (!force && hidden.value) || !crypto?.subtle) return;
    hidden.value = '';
    try {
        const ch = JSON.parse(raw) as {
            algorithm: string;
            challenge: string;
            maxnumber: number;
            salt: string;
            signature: string;
        };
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

    const sigInput = form.querySelector<HTMLInputElement>('input[name="_stoke_form_sig"]');
    const altEl = form.querySelector<HTMLElement>('[data-stoke-captcha="altcha"]');
    const tokenUrl = form.dataset.stokeTokenUrl;

    // 1. Always hydrate fresh single-use token + Altcha challenge from /token (static-cached & static-exported safe).
    const hydrateToken = (): Promise<void> => {
        if (!tokenUrl) return Promise.resolve();
        return fetch(tokenUrl, { headers: { Accept: 'application/json' }, credentials: 'same-origin' })
            .then((r) => (r.ok ? r.json() : null))
            .then((data: { token?: string; captcha?: { altcha_challenge?: unknown } } | null) => {
                if (sigInput && data?.token) sigInput.value = data.token;
                if (altEl && data?.captcha?.altcha_challenge) {
                    altEl.dataset.stokeAltchaChallenge = JSON.stringify(data.captcha.altcha_challenge);
                    return solveAltcha(altEl, true);
                }
            })
            .catch(() => {
                if (altEl?.dataset.stokeAltchaChallenge) return solveAltcha(altEl);
            });
    };
    let tokenReady: Promise<void> = tokenUrl
        ? hydrateToken()
        : altEl?.dataset.stokeAltchaChallenge
          ? solveAltcha(altEl)
          : Promise.resolve();

    // 2. Live show_when / hide_when conditions.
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

    // 3. File dropzone filename preview.
    form.querySelectorAll<HTMLElement>('[data-stoke-dropzone="true"]').forEach((zone) => {
        const inp = zone.querySelector<HTMLInputElement>('input[type="file"]');
        const sub = zone.querySelector<HTMLElement>('.stoke-dropzone-sub');
        if (!inp || !sub) return;
        inp.addEventListener('change', () => {
            const list = inp.files ? Array.from(inp.files).map((f) => f.name) : [];
            sub.textContent = list.length ? list.join(', ') : 'or drop it here';
        });
    });

    // 4. Optional international phone country-code selector.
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

    // 5. Precognition blur validation (`Precognition: true`) with per-field cancellation.
    const precogAborts = new Map<string, AbortController>();
    const abortFieldPrecog = (field: string): void => {
        precogAborts.get(field)?.abort();
        precogAborts.delete(field);
    };
    form.addEventListener('input', (ev) => {
        const t = ev.target;
        if (t instanceof HTMLInputElement || t instanceof HTMLTextAreaElement || t instanceof HTMLSelectElement) {
            if (t.name) abortFieldPrecog(nameToDotPath(t.name));
        }
    });
    form.addEventListener(
        'blur',
        (ev) => {
            if (form.dataset.stokeFormJs !== 'true') return;
            const target = ev.target;
            if (!(target instanceof HTMLInputElement || target instanceof HTMLTextAreaElement || target instanceof HTMLSelectElement)) return;
            if (!target.name || target.type === 'hidden' || target.type === 'file') return;
            const fieldName = nameToDotPath(target.name);
            abortFieldPrecog(fieldName);
            const ac = new AbortController();
            precogAborts.set(fieldName, ac);
            fetch(form.action, {
                method: 'POST',
                headers: {
                    Accept: 'application/json',
                    'Content-Type': 'application/json',
                    Precognition: 'true',
                    'Precognition-Validate-Only': fieldName,
                },
                body: JSON.stringify(collectValues(form)),
                credentials: 'same-origin',
                signal: ac.signal,
            })
                .then(async (r) => {
                    if (ac.signal.aborted) return;
                    if (r.status === 204) {
                        setFieldError(form, fieldName, null);
                    } else if (r.status === 422) {
                        const body = (await r.json()) as { errors?: Record<string, string[]> };
                        if (!ac.signal.aborted) setFieldError(form, fieldName, body.errors?.[fieldName]?.[0] ?? null);
                    }
                })
                .catch(() => {})
                .finally(() => {
                    if (precogAborts.get(fieldName) === ac) precogAborts.delete(fieldName);
                });
        },
        true,
    );

    // 6. Progressive AJAX submit with double-submit lock & focus management.
    let submitting = false;
    form.addEventListener('submit', async (ev) => {
        if (form.dataset.stokeFormJs !== 'true') return;
        ev.preventDefault();
        if (submitting) return;
        submitting = true;
        for (const ac of precogAborts.values()) ac.abort();
        precogAborts.clear();
        const btns = Array.from(form.querySelectorAll<HTMLButtonElement | HTMLInputElement>('button[type="submit"],input[type="submit"]'));
        btns.forEach((b) => (b.disabled = true));
        setBanner(form, null, '');

        try {
            await tokenReady;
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
                const targetUrl = safeRedirectUrl(data.redirect_url);
                if (targetUrl) {
                    window.location.assign(targetUrl);
                    return;
                }
                form.reset();
                form.querySelectorAll<HTMLElement>('.stoke-dropzone-sub').forEach((s) => {
                    s.textContent = 'or drop it here';
                });
                syncConditions();
                setBanner(form, 'success', data.message || 'Submission received.');
                tokenReady = hydrateToken();
            } else {
                if (data.errors) {
                    for (const [field, msgs] of Object.entries(data.errors)) {
                        if (msgs[0]) setFieldError(form, field, msgs[0]);
                    }
                }
                setBanner(form, 'error', data.message || 'Please check the form and try again.');
                const firstInvalid = form.querySelector<HTMLElement>(
                    '.stoke-field--error input:not([type="hidden"]),.stoke-field--error textarea,.stoke-field--error select:not(.stoke-phone-cc)',
                );
                if (firstInvalid) {
                    firstInvalid.focus();
                } else {
                    const banner = form.querySelector<HTMLElement>('.stoke-form-banner');
                    if (banner) {
                        banner.tabIndex = -1;
                        banner.focus();
                    }
                }
            }
        } catch {
            setBanner(form, 'error', 'Network error while submitting. Please try again.');
        } finally {
            submitting = false;
            btns.forEach((b) => (b.disabled = false));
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
