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
        const area = document.createElement('textarea');
        area.value = text;
        area.setAttribute('readonly', 'true');
        area.style.position = 'fixed';
        area.style.top = '-9999px';
        area.style.opacity = '0';
        document.body.appendChild(area);
        area.select();
        try {
            const ok = document.execCommand('copy');
            document.body.removeChild(area);
            return ok;
        } catch {
            document.body.removeChild(area);
            return false;
        }
    }
    return false;
}
