// Tiny history router. The server serves index.html for every non-API path, so deep links work.

import { parseSearch, type SearchQuery } from './search';

export type AdminTab = 'overview' | 'storage' | 'users';

export type Route =
  | { name: 'drive'; folder: string | null }
  | { name: 'labels'; ids: string[]; mode: 'all' | 'any' }
  | { name: 'search'; query: SearchQuery }
  | { name: 'recent' }
  | { name: 'trash' }
  | { name: 'tokens' }
  | { name: 'admin'; tab: AdminTab }
  | { name: 'notfound' };

export function parse(pathname: string, search: string): Route {
  const q = new URLSearchParams(search);
  const parts = pathname.split('/').filter(Boolean);
  switch (parts[0]) {
    case undefined:
      return { name: 'drive', folder: null };
    case 'folders':
      return parts[1] ? { name: 'drive', folder: decodeURIComponent(parts[1]) } : { name: 'drive', folder: null };
    case 'labels':
      return {
        name: 'labels',
        ids: (q.get('ids') ?? '').split(',').filter(Boolean),
        mode: q.get('mode') === 'any' ? 'any' : 'all',
      };
    case 'search':
      return { name: 'search', query: parseSearch(search) };
    case 'recent':
      return { name: 'recent' };
    case 'trash':
      return { name: 'trash' };
    case 'tokens':
      return { name: 'tokens' };
    case 'admin':
      return { name: 'admin', tab: parts[1] === 'storage' || parts[1] === 'users' ? parts[1] : 'overview' };
    default:
      return { name: 'notfound' };
  }
}

export function folderHref(id: string | null): string {
  return id ? `/folders/${encodeURIComponent(id)}` : '/';
}

export function labelsHref(ids: string[], mode: 'all' | 'any' = 'all'): string {
  if (ids.length === 0) return '/labels';
  return `/labels?ids=${ids.map(encodeURIComponent).join(',')}${mode === 'any' ? '&mode=any' : ''}`;
}

class Router {
  route = $state<Route>(parse(window.location.pathname, window.location.search));

  constructor() {
    window.addEventListener('popstate', () => this.sync());
    document.addEventListener('click', (e) => this.onClick(e));
  }

  sync(): void {
    this.route = parse(window.location.pathname, window.location.search);
  }

  go(href: string, replace = false): void {
    if (href === `${window.location.pathname}${window.location.search}`) return;
    if (replace) history.replaceState(null, '', href);
    else history.pushState(null, '', href);
    this.sync();
    window.scrollTo(0, 0);
  }

  private onClick(e: MouseEvent): void {
    if (e.defaultPrevented || e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
    const a = (e.target as Element | null)?.closest?.('a');
    if (!a || a.target || a.hasAttribute('download') || a.dataset['external'] !== undefined) return;
    const url = new URL(a.href, window.location.href);
    if (url.origin !== window.location.origin || url.pathname.startsWith('/api/') || url.pathname.startsWith('/auth/')) {
      return;
    }
    e.preventDefault();
    this.go(`${url.pathname}${url.search}`);
  }
}

export const router = new Router();
