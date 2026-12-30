import {
    AlertDialog,
    AlertDialogAction,
    AlertDialogCancel,
    AlertDialogContent,
    AlertDialogDescription,
    AlertDialogFooter,
    AlertDialogHeader,
    AlertDialogTitle,
} from '@/components/ui/alert-dialog';

export interface UnsavedChangesDialogProps {
    open: boolean;
    onCancel: () => void;
    onConfirmLeave: () => void;
    description?: string;
}

export function UnsavedChangesDialog({
    open,
    onCancel,
    onConfirmLeave,
    description = 'You have unsaved changes. Leave this page and discard them?',
}: UnsavedChangesDialogProps) {
    return (
        <AlertDialog
            open={open}
            onOpenChange={(next) => {
                if (!next) onCancel();
            }}
        >
            <AlertDialogContent>
                <AlertDialogHeader>
                    <AlertDialogTitle>Discard unsaved changes?</AlertDialogTitle>
                    <AlertDialogDescription>{description}</AlertDialogDescription>
                </AlertDialogHeader>
                <AlertDialogFooter>
                    <AlertDialogCancel onClick={onCancel}>Stay on page</AlertDialogCancel>
                    <AlertDialogAction
                        onClick={onConfirmLeave}
                        className="bg-danger text-white hover:bg-danger/90"
                    >
                        Leave without saving
                    </AlertDialogAction>
                </AlertDialogFooter>
            </AlertDialogContent>
        </AlertDialog>
    );
}
