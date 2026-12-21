import * as React from 'react';
import { Head, useForm, usePage } from '@inertiajs/react';
import { Check, CheckCircle2, CircleAlert, Eye, EyeOff } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Kbd } from '@/components/ui/kbd';
import { Label } from '@/components/ui/label';
import { AuthLayout } from '@/layouts/AuthLayout';
import { precognitiveValidate } from '@/lib/precognition';
import { cn } from '@/lib/utils';
import type { SharedPageProps } from '@/types/inertia';

interface PasswordStrength {
    score: 0 | 1 | 2 | 3 | 4;
    label: string;
    meetsMinLength: boolean;
}

function evaluatePasswordStrength(password: string): PasswordStrength {
    const meetsMinLength = password.length >= 12;
    if (!password) {
        return { score: 0, label: '', meetsMinLength: false };
    }

    let score = 0;
    if (password.length >= 8) score += 1;
    if (password.length >= 12) score += 1;
    if (/[a-z]/.test(password) && /[A-Z]/.test(password)) score += 1;
    if (/\d/.test(password) || /[^a-zA-Z0-9]/.test(password)) score += 1;

    const clamped = Math.max(1, Math.min(4, score)) as 1 | 2 | 3 | 4;
    const labels: Record<1 | 2 | 3 | 4, string> = {
        1: 'Weak',
        2: 'Fair',
        3: 'Strong',
        4: 'Very strong',
    };

    return {
        score: clamped,
        label: labels[clamped],
        meetsMinLength,
    };
}

/**
 * First-run administrator setup screen (`/cp/setup`, `T4.3`) matching Paraframe `frame:al6v6pa7k2`.
 * Accessible strictly while zero users exist in the operational database.
 */
export default function Setup() {
    const page = usePage<SharedPageProps>();
    const cpPrefix = page.props.brand?.cpPrefix || '/cp';

    const [showPassword, setShowPassword] = React.useState(false);
    const precognitionAbortRef = React.useRef<AbortController | null>(null);

    React.useEffect(() => {
        return () => {
            precognitionAbortRef.current?.abort();
        };
    }, []);

    const { data, setData, post, processing, errors, setError, clearErrors } = useForm({
        name: '',
        email: '',
        password: '',
        password_confirmation: '',
    });

    const emailValueRef = React.useRef(data.email);
    emailValueRef.current = data.email;
    const processingRef = React.useRef(processing);
    processingRef.current = processing;
    const submittingRef = React.useRef(false);

    const validateFieldPrecognitively = React.useCallback(
        (field: 'email') => {
            if (processingRef.current || submittingRef.current) {
                return;
            }
            const value = emailValueRef.current;
            if (typeof value !== 'string' || !value.trim()) {
                precognitionAbortRef.current?.abort();
                precognitionAbortRef.current = null;
                clearErrors(field);
                return;
            }
            const snapshot = value.trim();
            precognitionAbortRef.current?.abort();
            const controller = new AbortController();
            precognitionAbortRef.current = controller;

            void precognitiveValidate({
                url: `${cpPrefix}/setup`,
                method: 'POST',
                payload: { email: value },
                validateOnly: [field],
                signal: controller.signal,
                cpPrefix,
            })
                .then((result) => {
                    if (
                        controller.signal.aborted ||
                        precognitionAbortRef.current !== controller ||
                        processingRef.current ||
                        submittingRef.current ||
                        emailValueRef.current.trim() !== snapshot
                    ) {
                        return;
                    }
                    if (result.ok) {
                        clearErrors(field);
                    } else if (result.status === 422) {
                        const msg = result.errors[field];
                        if (msg) {
                            setError(field, msg);
                        } else {
                            clearErrors(field);
                        }
                    }
                })
                .catch(() => {
                    // Network/abort errors never block form submission.
                })
                .finally(() => {
                    if (precognitionAbortRef.current === controller) {
                        precognitionAbortRef.current = null;
                    }
                });
        },
        [clearErrors, cpPrefix, setError],
    );

    const strength = evaluatePasswordStrength(data.password);
    const passwordsMatch =
        data.password.length >= 12 &&
        data.password_confirmation.length > 0 &&
        data.password === data.password_confirmation;

    const handleSubmit = (event: React.FormEvent<HTMLFormElement>): void => {
        event.preventDefault();
        precognitionAbortRef.current?.abort();
        precognitionAbortRef.current = null;
        submittingRef.current = true;
        post(`${cpPrefix}/setup`, {
            preserveScroll: true,
            onFinish: () => {
                submittingRef.current = false;
            },
        });
    };

    return (
        <AuthLayout
            variant="setup"
            routeLabel={`${cpPrefix}/setup`}
            footer={
                <p>
                    Shown only while no users exist. Stored securely in your operational database.
                </p>
            }
        >
            <Head title="Create the first admin" />

            {/* Step Indicator */}
            <div className="mb-6 flex items-center gap-2.5 text-xs font-medium">
                <span className="inline-flex items-center gap-2 text-ink">
                    <span className="grid h-5 w-5 place-items-center rounded-full border border-signal bg-signal text-[11px] font-semibold text-on-signal tabular-nums">
                        1
                    </span>
                    <span>
                        <span className="font-normal text-ink-muted">1 of 2 · </span>Account
                    </span>
                </span>
                <span className="h-px flex-1 bg-border" aria-hidden="true" />
                <span className="inline-flex items-center gap-2 text-ink-muted">
                    <span className="grid h-5 w-5 place-items-center rounded-full border border-border-strong text-[11px] font-semibold text-ink-muted tabular-nums">
                        2
                    </span>
                    <span>Site</span>
                </span>
            </div>

            <h1 className="text-2xl font-bold leading-[1.25] tracking-[-0.5px] text-ink">
                Create the first admin
            </h1>

            <p className="mt-2 text-sm leading-[1.6] text-ink-secondary">
                This account can manage users, blueprints and MCP tokens.
                <br />
                You can also run{' '}
                <code className="whitespace-nowrap rounded-sm border border-border bg-subtle px-1.5 py-0.5 font-mono text-xs text-ink">
                    stoke user:create --super
                </code>{' '}
                <span className="whitespace-nowrap">from the terminal.</span>
            </p>

            <form onSubmit={handleSubmit} className="mt-6 flex flex-col gap-4" noValidate>
                <div className="flex flex-col gap-1.5">
                    <Label htmlFor="setup-name">Name</Label>
                    <Input
                        id="setup-name"
                        name="name"
                        type="text"
                        autoComplete="name"
                        autoFocus
                        required
                        value={data.name}
                        onChange={(e) => setData('name', e.target.value)}
                        placeholder="Theo Brennan"
                        aria-invalid={Boolean(errors.name)}
                    />
                    {errors.name && (
                        <div role="alert" className="flex items-start gap-1.5 text-[13px] text-danger">
                            <CircleAlert className="mt-0.5 h-4 w-4 shrink-0" strokeWidth={1.75} aria-hidden="true" />
                            <span>{errors.name}</span>
                        </div>
                    )}
                </div>

                <div className="flex flex-col gap-1.5">
                    <Label htmlFor="setup-email">Email</Label>
                    <Input
                        id="setup-email"
                        name="email"
                        type="email"
                        autoComplete="email"
                        required
                        value={data.email}
                        onChange={(e) => {
                            precognitionAbortRef.current?.abort();
                            precognitionAbortRef.current = null;
                            clearErrors('email');
                            emailValueRef.current = e.target.value;
                            setData('email', e.target.value);
                        }}
                        onBlur={() => validateFieldPrecognitively('email')}
                        placeholder="theo@fieldnotes.dev"
                        aria-invalid={Boolean(errors.email)}
                    />
                    {errors.email && (
                        <div role="alert" className="flex items-start gap-1.5 text-[13px] text-danger">
                            <CircleAlert className="mt-0.5 h-4 w-4 shrink-0" strokeWidth={1.75} aria-hidden="true" />
                            <span>{errors.email}</span>
                        </div>
                    )}
                </div>

                <div className="flex flex-col gap-1.5" id="password-field">
                    <Label htmlFor="setup-password">Password</Label>
                    <div className="relative flex items-center">
                        <Input
                            id="setup-password"
                            name="password"
                            type={showPassword ? 'text' : 'password'}
                            autoComplete="new-password"
                            required
                            minLength={12}
                            value={data.password}
                            onChange={(e) => setData('password', e.target.value)}
                            placeholder="At least 12 characters"
                            aria-invalid={Boolean(errors.password)}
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
                                <EyeOff className="h-4 w-4" strokeWidth={1.75} aria-hidden="true" />
                            ) : (
                                <Eye className="h-4 w-4" strokeWidth={1.75} aria-hidden="true" />
                            )}
                        </button>
                    </div>

                    {/* 4-segment Password Strength Meter */}
                    <div className="mt-0.5 grid grid-cols-4 gap-1" aria-hidden="true">
                        {[1, 2, 3, 4].map((segment) => {
                            const active = strength.score >= segment;
                            const barColor = !active
                                ? 'bg-border'
                                : strength.score >= 3
                                  ? 'bg-published'
                                  : strength.score === 2
                                    ? 'bg-draft'
                                    : 'bg-danger-fill';
                            return (
                                <span
                                    key={segment}
                                    className={cn('h-1 rounded-[2px] transition-colors', barColor)}
                                />
                            );
                        })}
                    </div>

                    <div className="flex items-center justify-between text-xs text-ink-muted">
                        <span
                            className={cn(
                                'inline-flex items-center gap-1.5 font-medium',
                                strength.meetsMinLength ? 'text-published' : 'text-ink-muted',
                            )}
                        >
                            <Check className="h-[13px] w-[13px]" strokeWidth={2} aria-hidden="true" />
                            <span>12+ characters</span>
                        </span>
                        {strength.label && (
                            <span
                                className={cn(
                                    'font-medium',
                                    strength.score >= 3
                                        ? 'text-published'
                                        : strength.score === 2
                                          ? 'text-draft'
                                          : 'text-danger',
                                )}
                            >
                                {strength.label}
                            </span>
                        )}
                    </div>

                    {errors.password && (
                        <div role="alert" className="flex items-start gap-1.5 text-[13px] text-danger">
                            <CircleAlert className="mt-0.5 h-4 w-4 shrink-0" strokeWidth={1.75} aria-hidden="true" />
                            <span>{errors.password}</span>
                        </div>
                    )}
                </div>

                <div className="flex flex-col gap-1.5">
                    <Label htmlFor="setup-password-confirmation">Confirm password</Label>
                    <div className="relative flex items-center">
                        <Input
                            id="setup-password-confirmation"
                            name="password_confirmation"
                            type={showPassword ? 'text' : 'password'}
                            autoComplete="new-password"
                            required
                            value={data.password_confirmation}
                            onChange={(e) => setData('password_confirmation', e.target.value)}
                            placeholder="Re-enter your password"
                            aria-invalid={Boolean(errors.password_confirmation)}
                            className="pr-10"
                        />
                        {passwordsMatch && (
                            <CheckCircle2
                                className="pointer-events-none absolute right-2.5 h-4 w-4 text-published"
                                strokeWidth={1.75}
                                aria-label="Passwords match"
                            />
                        )}
                    </div>
                    {errors.password_confirmation && (
                        <div role="alert" className="flex items-start gap-1.5 text-[13px] text-danger">
                            <CircleAlert className="mt-0.5 h-4 w-4 shrink-0" strokeWidth={1.75} aria-hidden="true" />
                            <span>{errors.password_confirmation}</span>
                        </div>
                    )}
                </div>

                <Button type="submit" size="lg" disabled={processing} className="mt-2 w-full">
                    <span>{processing ? 'Creating admin…' : 'Create admin and continue'}</span>
                    <Kbd variant="on-accent">↵</Kbd>
                </Button>
            </form>
        </AuthLayout>
    );
}
