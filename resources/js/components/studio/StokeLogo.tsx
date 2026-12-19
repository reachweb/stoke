import type { SharedBrand } from '@/types/inertia';
import { cn } from '@/lib/utils';

const ROBIN_BODY_PATH =
    'M648.8 5.6C749.1 5.6 830.6 70.1 860.3 160.9L992.8 219L873.1 271.5C877.3 367.4 898.2 429.3 898.2 525.9C898.2 745.2 721.9 912.9 498.3 912.9C416.6 912.9 382.2 892.5 313.4 892.5C236 892.5 175.8 936.5 102.7 1016.1L3.8 955.9C184.4 676.4 283.3 476.5 328.5 306.6C382.2 104.5 524.1 5.6 648.8 5.6ZM752 192.7C752 174.2 737.1 159.3 718.7 159.3C700.3 159.3 685.3 174.2 685.3 192.7C685.3 211.1 700.3 226 718.7 226C737.1 226 752 211.1 752 192.7Z';

const WORDMARK_PATH =
    'M1143.5 758L1266.5 679C1302.4 734.1 1358.8 769 1425.5 769C1463.5 769 1505.5 756 1505.5 711C1505.5 659.2 1430.5 644.8 1391.5 636C1267.7 608.2 1163.5 558.9 1163.5 417C1163.5 274.2 1287.4 203 1417.5 203C1518.7 203 1610.6 241.1 1665.5 329L1542.5 417C1510.6 374.9 1458.1 356 1406.5 356C1371.4 356 1326.5 366.9 1326.5 410C1326.5 458.6 1401.8 471.7 1437.5 480C1563.5 509.3 1674.5 557.9 1674.5 704C1674.5 849.2 1548.2 917 1416.5 917C1297.9 917 1198.2 865.5 1143.5 758ZM1760.5 560L1684.5 560L1684.5 410L1758.5 410L1792.5 291L1922.5 291L1922.5 410L2033.5 410L2033.5 560L1922.5 560L1922.5 687C1922.5 727.6 1939.6 753 1982.5 753C1999.8 753 2017.1 749.5 2033.5 744L2033.5 896C2005 905 1976.3 908 1946.5 908C1826.9 908 1760.5 854.4 1760.5 731L1760.5 560ZM2333.5 913C2182.2 913 2074.5 808 2074.5 656C2074.5 504 2181.7 397 2333.5 397C2486.9 397 2593.5 502.4 2593.5 656C2593.5 809.8 2486.1 913 2333.5 913ZM2333.5 755C2392.4 755 2429.5 712.6 2429.5 655C2429.5 597.4 2392.4 555 2333.5 555C2275.1 555 2238.5 598.4 2238.5 655C2238.5 711.1 2275.8 755 2333.5 755ZM2658.5 219L2819.5 219L2819.5 575L2965.5 410L3144.5 410L2944.5 640L3150.5 900L2962.5 900L2819.5 719L2819.5 900L2658.5 900L2658.5 219ZM3608.5 703L3264.5 703C3274.7 762.3 3320.4 786 3377.5 786C3427.1 786 3461.3 768.5 3488.5 727L3596.5 785C3550 870.4 3459.7 909 3365.5 909C3212.4 909 3118.5 805.8 3118.5 655C3118.5 508.3 3215.1 397 3365.5 397C3513.8 397 3612.5 507.7 3612.5 653C3612.5 667.2 3611.9 689.3 3608.5 703ZM3267.5 593L3465.5 593C3453.3 544.3 3417.1 522 3367.5 522C3320.1 522 3278.9 545.3 3267.5 593Z';

export interface StokeLogoProps {
    variant: 'logo' | 'robin';
    className?: string;
    /** Set true when the enclosing link or label already provides the accessible name "Stoke". */
    decorative?: boolean;
}

/**
 * Returns `true` only while the workspace uses the default Stoke brand (`brand.name === "Stoke"`
 * and `brand.logo_svg` is unset/empty). Any white-label override keeps the site's monogram + name.
 */
export function shouldUseStokeLogo(
    brand?: Pick<SharedBrand, 'name' | 'logoSvg'> | null,
): boolean {
    const name = brand?.name?.trim() ?? 'Stoke';
    const customLogoSvg = brand?.logoSvg?.trim() ?? '';
    return name === 'Stoke' && customLogoSvg.length === 0;
}

/**
 * Inline Stoke robin logo verbatim from `resources/brand/stoke-{logo,robin}-{light,dark}.svg`.
 * Colors map to dedicated `--logo-body` and `--logo-coral` CSS tokens so light/dark artwork
 * switches automatically under `.dark` and stays immune to custom white-label `brand.accent_hex`.
 */
export function StokeLogo({ variant, className, decorative = false }: StokeLogoProps) {
    const isFullLogo = variant === 'logo';

    return (
        <svg
            xmlns="http://www.w3.org/2000/svg"
            viewBox={isFullLogo ? '0 0 3616 1020' : '0 0 1000 1020'}
            role={decorative ? undefined : 'img'}
            aria-label={decorative ? undefined : 'Stoke'}
            aria-hidden={decorative ? true : undefined}
            data-stoke-logo={variant}
            className={cn('block h-7 w-auto shrink-0', className)}
        >
            <path fill="var(--logo-body)" d={ROBIN_BODY_PATH} />
            <circle cx="649" cy="587" r="190" fill="var(--logo-coral)" />
            {isFullLogo && <path fill="var(--logo-body)" d={WORDMARK_PATH} />}
        </svg>
    );
}
