import type { Session } from '@/components/layout/app-sidebar';
import type { Project } from '@/components/dialogs/new-project-dialog';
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

/** A project, or one session in a project: what rename and delete act on. */
export type ItemTarget =
  { kind: 'project'; project: Project } | { kind: 'session'; project: Project; session: Session };

interface ConfirmDeleteDialogProps {
  /** What is about to be deleted; null keeps the dialog closed. */
  target: ItemTarget | null;
  onCancel: () => void;
  onConfirm: () => void;
}

export function ConfirmDeleteDialog({ target, onCancel, onConfirm }: ConfirmDeleteDialogProps) {
  return (
    <AlertDialog
      open={target !== null}
      onOpenChange={open => {
        if (!open) onCancel();
      }}
    >
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>{target?.kind === 'project' ? 'Delete project?' : 'Delete session?'}</AlertDialogTitle>
          <AlertDialogDescription>
            {target?.kind === 'project'
              ? `Remove "${target.project.name}" from ant. Its files and its history in ant are kept.`
              : target?.kind === 'session'
                ? `Remove session "${target.session.title}" from the list. Its history stays in ant.`
                : ''}
          </AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel>Cancel</AlertDialogCancel>
          <AlertDialogAction variant="destructive" onClick={onConfirm}>
            Delete
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}
