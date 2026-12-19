import * as React from 'react';
import { Head, useForm, usePage } from '@inertiajs/react';
import { CircleAlert, Eye, EyeOff, Fingerprint, KeyRound } from 'lucide-react';
import { toast } from 'sonner';
import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { AuthLayout } from '@/layouts/AuthLayout';
import type { SharedPageProps } from '@/types/inertia';

export interface LoginPageProps {
    siteName?: string;
    siteDomain?: string;
    siteMonogram?: string;
    passkeyEnabled?: boolean;
    ssoEnabled?: boolean;
    status?: string | null;
}

/**
 * Control Panel Sign-In screen (`/cp/login`, `T4.3`) matching Paraframe
 * `frame:cie9v3b3je` (default light) and `frame:z4z0csskqi` (wrong password + lockout warning).
 */
export default function Login({
    siteName,
    siteDomain,
    siteMonogram,
    passkeyEnabled = false,
    ssoEnabled = false,
    status,
}: LoginPageProps) {
    const page = usePage<SharedPageProps>();
    const cpPrefix = page.props.brand?.cpPrefix || '/cp';

    const [showPassword, setShowPassword] = React.useState(false);
    const passwordRef = React.useRef<HTMLInputElement>(null);

    const { data, setData, post, processing, errors } = useForm({
        email: '',
        password: '',
        remember: false,
    });

    const handleSubmit = (event: React.FormEvent<HTMLFormElement>): void => {
        event.preventDefault();
        post(`${cpPrefix}/login`, {
            preserveScroll: true,
            onError: (formErrors) => {
                setData('password', '');
                requestAnimationFrame(() => passwordRef.current?.focus());
                const count = Object.keys(formErrors).length || 1;
                toast.error("Couldn't sign you in", {
                    description: `${count} ${count === 1 ? 'field needs' : 'fields need'} attention.`,
                });
            },
        });
    };

    const handleForgotPassword = (): void => {
        toast('Password reset', {
            description:
                'Ask a site admin to update your account, or run `stoke user:create --super` from the server terminal.',
        });
    };

    const handleAskAdmin = (): void => {
        toast('Request Control Panel access', {
            description:
                'Accounts are provisioned by your site administrator via the Control Panel or `stoke user:create`.',
        });
    };

    const hasAlternateMethods = passkeyEnabled || ssoEnabled;

    return (
        <AuthLayout
            variant="login"
            siteName={siteName}
            siteDomain={siteDomain}
            siteMonogram={siteMonogram}
            belowCard={
                <p>
                    Don&rsquo;t have access?{' '}
                    <button
                        type="button"
                        onClick={handleAskAdmin}
                        className="font-medium text-ink underline decoration-border-strong underline-offset-[3px] transition-colors hover:decoration-signal-strong cursor-pointer"
                    >
                        Ask your site admin
                    </button>
                </p>
            }
        >
            <Head title="Sign in" />

            {status && (
                <div
                    role="status"
                    className="mb-4 rounded-sm border border-border bg-subtle px-3 py-2 text-[13px] text-ink-secondary"
                >
                    {status}
                </div>
            )}

            <form onSubmit={handleSubmit} noValidate>
                <div className="mb-4 flex flex-col gap-1.5">
                    <Label htmlFor="login-email">Email</Label>
                    <Input
                        id="login-email"
                        name="email"
                        type="email"
                        autoComplete="email"
                        autoFocus
                        required
                        value={data.email}
                        onChange={(e) => setData('email', e.target.value)}
                        placeholder="you@example.com"
                        aria-invalid={Boolean(errors.email)}
                        aria-describedby={errors.email ? 'email-error' : undefined}
                    />
                    {errors.email && (
                        <div
                            id="email-error"
                            role="alert"
                            className="flex items-start gap-1.5 text-[13px] leading-[1.45] text-danger"
                        >
                            <CircleAlert
                                className="mt-0.5 h-4 w-4 shrink-0"
                                strokeWidth={1.75}
                                aria-hidden="true"
                            />
                            <span>{errors.email}</span>
                        </div>
                    )}
                </div>

                <div className="mb-4 flex flex-col gap-1.5">
                    <div className="flex items-baseline justify-between">
                        <Label htmlFor="login-password">Password</Label>
                        <button
                            type="button"
                            onClick={handleForgotPassword}
                            className="text-[13px] font-medium text-ink-secondary underline decoration-border-strong underline-offset-[3px] transition-colors hover:text-ink hover:decoration-signal-strong cursor-pointer"
                        >
                            Forgot password?
                        </button>
                    </div>

                    <div className="relative flex items-center">
                        <Input
                            ref={passwordRef}
                            id="login-password"
                            name="password"
                            type={showPassword ? 'text' : 'password'}
                            autoComplete="current-password"
                            required
                            value={data.password}
                            onChange={(e) => setData('password', e.target.value)}
                            placeholder="Enter your password"
                            aria-invalid={Boolean(errors.password)}
                            aria-describedby={errors.password ? 'password-error' : undefined}
                            className="pr-10"
                        />
                        <button
                            type="button"
                            onClick={() => setShowPassword((prev) => !prev)}
                            aria-label={showPassword ? 'Hide password' : 'Show password'}
                            aria-pressed={showPassword}
                            className="absolute right-1.5 grid h-7 w-7 place-items-center rounded-sm text-ink-muted transition-colors hover:bg-subtle hover:text-ink cursor-pointer"
                        >
                            {showPassword ? (
                                <EyeOff className="h-4 w-4" strokeWidth={1.5} aria-hidden="true" />
                            ) : (
                                <Eye className="h-4 w-4" strokeWidth={1.5} aria-hidden="true" />
                            )}
                        </button>
                    </div>

                    {errors.password && (
                        <div
                            id="password-error"
                            role="alert"
                            className="flex items-start gap-1.5 text-[13px] leading-[1.45] text-danger"
                        >
                            <CircleAlert
                                className="mt-0.5 h-4 w-4 shrink-0"
                                strokeWidth={1.75}
                                aria-hidden="true"
                            />
                            <span>{errors.password}</span>
                        </div>
                    )}
                </div>

                <label className="mb-6 mt-1 flex cursor-pointer items-center gap-2 text-[13px] text-ink-secondary select-none">
                    <Checkbox
                        id="login-remember"
                        checked={data.remember}
                        onCheckedChange={(checked) => setData('remember', checked === true)}
                    />
                    <span>Remember this device</span>
                </label>

                <Button type="submit" disabled={processing} className="w-full font-semibold">
                    {processing ? 'Signing in…' : 'Sign in'}
                </Button>

                {hasAlternateMethods && (
                    <>
                        <div className="my-5 flex items-center gap-3 text-xs text-ink-muted">
                            <span className="h-px flex-1 bg-border" aria-hidden="true" />
                            <span>or</span>
                            <span className="h-px flex-1 bg-border" aria-hidden="true" />
                        </div>
                        <div className="flex flex-col gap-2">
                            {passkeyEnabled && (
                                <Button type="button" variant="secondary" className="w-full">
                                    <Fingerprint className="h-4 w-4 text-ink-secondary" strokeWidth={1.5} aria-hidden="true" />
                                    <span>Sign in with a passkey</span>
                                </Button>
                            )}
                            {ssoEnabled && (
                                <Button type="button" variant="secondary" className="w-full">
                                    <KeyRound className="h-4 w-4 text-ink-secondary" strokeWidth={1.5} aria-hidden="true" />
                                    <span>Continue with SSO</span>
                                </Button>
                            )}
                        </div>
                    </>
                )}
            </form>
        </AuthLayout>
    );
}
