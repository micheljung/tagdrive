import type { IconName } from '../components/Icon.svelte';
import type { ActivityView, FileCategory, UserRef } from './types';

export const CATEGORY: Record<FileCategory, { label: string; icon: IconName }> = {
  video: { label: 'Videos', icon: 'video' },
  image: { label: 'Images', icon: 'image' },
  document: { label: 'Documents', icon: 'document' },
  audio: { label: 'Audio', icon: 'audio' },
  archive: { label: 'Archives', icon: 'archive' },
  other: { label: 'Other', icon: 'file' },
};

export function userName(u: Pick<UserRef, 'id' | 'email' | 'display_name'>): string {
  return u.display_name || u.email || u.id.slice(0, 8);
}

/** What happened, to follow the user's name. Names of other users' items are not sent. */
export function actionText(a: Pick<ActivityView, 'change' | 'name'>): string {
  if (a.change === null) return 'signed in';
  const item = a.name ? `“${a.name}”` : a.change.startsWith('label.') ? 'a label' : 'an item';
  switch (a.change) {
    case 'node.created':
      return `added ${item}`;
    case 'node.updated':
      return `renamed or moved ${item}`;
    case 'node.revision':
      return `uploaded a new version of ${item}`;
    case 'node.labels':
      return `changed the labels of ${item}`;
    case 'node.trashed':
      return `moved ${item} to the trash`;
    case 'node.restored':
      return `restored ${item}`;
    case 'node.deleted':
      return `permanently deleted ${item}`;
    case 'label.created':
      return a.name ? `created label ${item}` : 'created a label';
    case 'label.updated':
      return a.name ? `changed label ${item}` : 'changed a label';
    case 'label.deleted':
      return a.name ? `deleted label ${item}` : 'deleted a label';
  }
}
