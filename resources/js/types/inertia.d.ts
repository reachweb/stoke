import '@inertiajs/core';

export interface SharedBrand {
    name: string;
    accentHex: string;
    cpPrefix: string;
}

export interface SharedPageProps {
    brand: SharedBrand;
    [key: string]: unknown;
}

declare module '@inertiajs/core' {
    export interface InertiaConfig {
        sharedPageProps: SharedPageProps;
    }
}
