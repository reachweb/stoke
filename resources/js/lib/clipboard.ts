/**
 * Copies `text` to the system clipboard using the modern Clipboard API with a
 * graceful hidden-textarea fallback for non-HTTPS local studio deployments.
 */
export async function copyTextToClipboard(text: string): Promise<boolean> {
    if (typeof navigator !== 'undefined' && navigator.clipboard?.writeText) {
        try {
            await navigator.clipboard.writeText(text);
            return true;
        } catch {
            // Fall through to legacy textarea copy when clipboard API is blocked.
        }
    }
    if (typeof document !== 'undefined') {
        const previousActive =
            document.activeElement instanceof HTMLElement ? document.activeElement : null;
        const activeDialog =
            previousActive?.closest<HTMLElement>('[role="dialog"], [role="alertdialog"], dialog') ??
            null;
        const openDialogs = document.querySelectorAll<HTMLElement>(
            '[role="dialog"], [role="alertdialog"], dialog[open]',
        );
        const fallbackDialog =
            openDialogs.length > 0 ? openDialogs[openDialogs.length - 1] : null;
        const container = activeDialog ?? fallbackDialog ?? document.body;
        if (!container) {
            return false;
        }

        const area = document.createElement('textarea');
        area.value = text;
        area.setAttribute('readonly', 'true');
        area.setAttribute('aria-hidden', 'true');
        area.tabIndex = -1;
        area.style.position = 'fixed';
        area.style.top = '-9999px';
        area.style.left = '-9999px';
        area.style.opacity = '0';
        area.style.pointerEvents = 'none';
        container.appendChild(area);
        try {
            area.focus({ preventScroll: true });
            area.select();
            area.setSelectionRange(0, text.length);
            return document.execCommand('copy');
        } catch {
            return false;
        } finally {
            if (area.parentNode) {
                area.parentNode.removeChild(area);
            }
            if (previousActive && previousActive.isConnected) {
                try {
                    previousActive.focus({ preventScroll: true });
                } catch {
                    previousActive.focus();
                }
            }
        }
    }
    return false;
}
