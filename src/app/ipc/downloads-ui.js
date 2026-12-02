(() => {
    if (!window.ipc || window.__stremioDownloadsUiInstalled) return;
    window.__stremioDownloadsUiInstalled = true;

    const send = (name, data = {}) => window.ipc.postMessage(JSON.stringify({ type: 6, args: [name, data] }));
    const state = { snapshot: null, error: null, open: false, timer: null, toastTimer: null, host: null, contentArea: null, shadow: null, navLink: null, previousNavSelection: null, previousContentVisibility: new Map(), concurrencySelect: null, selectedSeriesKey: null, toast: null, nativeDownloadsRoute: false, downloadPlaylist: null, downloadPlayback: null, openingDownloadId: null, playerPlaylistHost: null, playerPlaylistRoot: null, playerPlaylistSignature: null, playerPlaylistPosition: null };

    const formatBytes = (value) => {
        if (!Number.isFinite(value) || value < 0) return '—';
        if (value < 1024) return `${value} B`;
        const units = ['KB', 'MB', 'GB', 'TB'];
        let size = value / 1024;
        let index = 0;
        while (size >= 1024 && index < units.length - 1) {
            size /= 1024;
            index++;
        }
        return `${size.toFixed(size >= 10 ? 0 : 1)} ${units[index]}`;
    };

    const formatPlaybackTime = (value) => {
        if (!Number.isFinite(value) || value < 0) return '0:00';
        const seconds = Math.floor(value);
        const hours = Math.floor(seconds / 3600);
        const minutes = Math.floor((seconds % 3600) / 60);
        const remainder = seconds % 60;
        return hours > 0
            ? `${hours}:${String(minutes).padStart(2, '0')}:${String(remainder).padStart(2, '0')}`
            : `${minutes}:${String(remainder).padStart(2, '0')}`;
    };

    const qualityLabel = (task) => {
        const pattern = /\b(4320p|2160p|1440p|1080p|720p|576p|480p|360p|240p|8k|4k|uhd|fhd|hd)\b/i;
        for (const value of [task.streamName, task.description]) {
            const match = typeof value === 'string' ? value.match(pattern) : null;
            if (match) return match[1].toLowerCase().endsWith('k') || /^(uhd|fhd|hd)$/i.test(match[1])
                ? match[1].toUpperCase()
                : match[1].toLowerCase();
        }
        return null;
    };

    const post = (name, data = {}) => {
        try {
            send(name, data);
            return true;
        } catch (error) {
            state.error = String(error);
            render();
            return false;
        }
    };

    const node = (tag, className, text) => {
        const value = document.createElement(tag);
        if (className) value.className = className;
        if (text !== undefined) value.textContent = text;
        return value;
    };

    const style = `
        :host { all: initial; display: block; position: fixed; z-index: 1; pointer-events: none; color: #f5f3ff; font: 15px/1.45 system-ui, sans-serif; }
        * { box-sizing: border-box; }
        .panel { display: none; position: absolute; inset: 0; overflow: auto; padding: 2rem clamp(1.25rem, 4vw, 3.5rem); background: var(--background-color, #11101e); pointer-events: auto; }
        :host([open]) .panel { display: block; }
        header { display: flex; align-items: flex-start; justify-content: space-between; gap: 1rem; margin-bottom: 1.25rem; }
        h1 { margin: 0; font-size: 1.65rem; font-weight: 600; }
        .summary { margin-top: .35rem; color: #bbb7ca; font-size: .88rem; overflow-wrap: anywhere; }
        .concurrency { display: flex; align-items: center; gap: .65rem; margin-top: .65rem; color: #bbb7ca; font-size: .84rem; }
        .concurrency select { color-scheme: dark; min-width: 3.25rem; padding: .35rem .65rem; border: 1px solid rgba(255,255,255,.16); border-radius: .5rem; color: #f5f3ff; background: #252332; font: inherit; }
        .concurrency option { color: #f5f3ff; background: #252332; }
        button { color: inherit; font: inherit; cursor: pointer; }
        .actions { display: flex; align-items: center; gap: .5rem; }
        .button { padding: .55rem .85rem; border: 1px solid rgba(255,255,255,.16); border-radius: .65rem; background: rgba(255,255,255,.08); }
        .button:hover { background: rgba(255,255,255,.16); }
        .download-toast { position: absolute; top: 1rem; right: 1rem; z-index: 3; max-width: min(28rem, calc(100% - 2rem)); padding: .8rem 1rem; border: 1px solid rgba(255,255,255,.14); border-radius: .75rem; color: #f5f3ff; background: #292637; box-shadow: 0 8px 30px rgba(0,0,0,.35); pointer-events: none; }
        .download-toast[hidden] { display: none; }
        .storage { display: flex; flex-wrap: wrap; gap: .5rem 1.5rem; margin: 1rem 0 1.5rem; color: #bdb9cb; font-size: .85rem; }
        .error { margin: .75rem 0; color: #ff9b9b; overflow-wrap: anywhere; }
        .empty { padding: 3rem 1rem; color: #bbb7ca; text-align: center; }
        .list { display: grid; gap: .75rem; }
        .series-root { display: grid; gap: .85rem; margin-top: .6rem; }
        .series-root-heading { margin: 0; font-size: 1rem; font-weight: 600; color: #bbb7ca; }
        .series-list { display: grid; gap: .65rem; }
        .series-entry { display: grid; grid-template-columns: 1fr; border: 1px solid rgba(255,255,255,.09); border-radius: .9rem; background: rgba(255,255,255,.045); }
        .series-open { display: flex; align-items: center; gap: 1rem; width: 100%; padding: .9rem; border: 0; border-radius: inherit; color: inherit; background: transparent; text-align: left; }
        .series-open:hover, .series-open:focus-visible { background: rgba(255,255,255,.07); }
        .series-poster { flex: none; width: 5rem; height: 6rem; border-radius: .5rem; object-fit: cover; background: rgba(255,255,255,.08); }
        .series-entry-details { display: grid; gap: .25rem; min-width: 0; }
        .series-heading { margin: 0; font-size: 1.15rem; font-weight: 600; }
        .series-count { color: #bbb7ca; font-size: .84rem; }
        .title-row { display: flex; align-items: center; gap: .75rem; }
        .back-button { padding: .25rem .5rem; border: 0; border-radius: .45rem; color: #bbb7ca; background: transparent; }
        .back-button:hover, .back-button:focus-visible { color: #fff; background: rgba(255,255,255,.1); }
        .back-button[hidden] { display: none; }
        .series-content { display: grid; gap: .85rem; }
        .series-play-all { justify-self: start; }
        .season-group { display: grid; gap: .55rem; }
        .season-heading { margin: 0; color: #bbb7ca; font-size: .9rem; font-weight: 600; }
        .season-list { display: grid; gap: .65rem; }
        .item { display: grid; grid-template-columns: 5rem minmax(0,1fr) auto; align-items: center; gap: 1rem; padding: .9rem; border: 1px solid rgba(255,255,255,.09); border-radius: .9rem; background: rgba(255,255,255,.045); }
        .poster { width: 5rem; height: 6rem; border-radius: .5rem; object-fit: cover; background: rgba(255,255,255,.08); }
        .details { min-width: 0; }
        .title { margin: 0 0 .35rem; font-size: 1rem; font-weight: 600; overflow-wrap: anywhere; }
        .metadata { display: flex; flex-wrap: wrap; gap: .25rem .9rem; color: #bdb9cb; font-size: .83rem; }
        .quality { margin-top: .25rem; color: #bdb9cb; font-size: .8rem; }
        progress { display: block; width: min(100%, 32rem); height: .45rem; margin-top: .65rem; accent-color: #8061ff; }
        .task-error { margin-top: .35rem; color: #ff9b9b; font-size: .82rem; overflow-wrap: anywhere; }
        .item-actions { display: flex; gap: .4rem; }
        .item-actions .button { min-width: 2.5rem; }
        .button:disabled { cursor: not-allowed; opacity: .45; }
        @media (max-width: 720px) {
            .panel { padding: 1rem; }
            .item { grid-template-columns: 3.5rem minmax(0,1fr); gap: .7rem; }
            .poster { width: 3.5rem; height: 4.5rem; }
            .item-actions { grid-column: 2; }
        }
    `;

    const releasePageHost = () => {
        if (state.toastTimer) window.clearTimeout(state.toastTimer);
        state.toastTimer = null;
        setUnderlyingContentHidden(false);
        state.host?.remove();
        state.host = null;
        state.contentArea = null;
        state.shadow = null;
        state.location = null;
        state.title = null;
        state.backButton = null;
        state.concurrencySelect = null;
        state.storage = null;
        state.errorNode = null;
        state.list = null;
        state.toast = null;
    };

    const createPanel = () => {
        const contentArea = findContentArea();
        if (state.host && (!state.host.isConnected || (contentArea && state.contentArea !== contentArea))) releasePageHost();
        if (state.host) {
            if (contentArea) updatePanelBounds(contentArea);
            return;
        }
        if (!contentArea) return;
        state.host = document.createElement('div');
        state.host.id = 'stremio-native-downloads';
        state.host.style.cssText = 'position:fixed;top:0;left:0;width:0;height:0;margin:0;padding:0;transform:none;z-index:1;pointer-events:none;';
        for (const property of ['--background-color']) {
            const value = getComputedStyle(document.body).getPropertyValue(property);
            if (value) state.host.style.setProperty(property, value);
        }
        state.shadow = state.host.attachShadow({ mode: 'open' });
        const stylesheet = node('style');
        stylesheet.textContent = style;
        const panel = node('section', 'panel');
        panel.setAttribute('role', 'region');
        panel.setAttribute('aria-label', 'Downloads');
        const heading = node('div');
        const backButton = node('button', 'back-button', '← Downloads');
        backButton.type = 'button';
        backButton.hidden = true;
        backButton.setAttribute('aria-label', 'Back to downloads');
        backButton.addEventListener('click', () => {
            state.selectedSeriesKey = null;
            state.list.scrollTop = 0;
            render();
        });
        const title = node('h1', '', 'Downloads');
        const titleRow = node('div', 'title-row');
        titleRow.append(backButton, title);
        const location = node('div', 'summary', 'Download location: —');
        const concurrency = node('label', 'concurrency');
        concurrency.append(node('span', '', 'Simultaneous downloads'));
        const concurrencySelect = node('select');
        for (let value = 1; value <= 8; value++) {
            const option = node('option', '', String(value));
            option.value = String(value);
            concurrencySelect.append(option);
        }
        concurrencySelect.addEventListener('change', () => post('downloads-set-concurrency', {
            maxConcurrentDownloads: Number(concurrencySelect.value),
        }));
        concurrency.append(concurrencySelect);
        heading.append(titleRow, location, concurrency);
        const headerActions = node('div', 'actions');
        const choose = node('button', 'button', 'Choose location');
        choose.type = 'button';
        choose.addEventListener('click', () => post('downloads-pick-directory'));
        headerActions.append(choose);
        const header = node('header');
        header.append(heading, headerActions);
        const storage = node('div', 'storage');
        const error = node('div', 'error');
        error.setAttribute('role', 'alert');
        const list = node('div', 'list');
        const toast = node('div', 'download-toast');
        toast.hidden = true;
        toast.setAttribute('role', 'status');
        toast.setAttribute('aria-live', 'polite');
        panel.append(header, storage, error, list);
        state.shadow.append(stylesheet, panel, toast);
        state.contentArea = contentArea;
        document.body.append(state.host);
        updatePanelBounds(contentArea);
        state.location = location;
        state.title = title;
        state.backButton = backButton;
        state.concurrencySelect = concurrencySelect;
        state.storage = storage;
        state.errorNode = error;
        state.list = list;
        state.toast = toast;
        state.host.toggleAttribute('open', state.open);
        if (state.navLink) state.navLink.classList.toggle('selected', state.open);
        if (state.snapshot) render();
    };

    const showToast = (message) => {
        if (!state.toast) return;
        state.toast.textContent = message;
        state.toast.hidden = false;
        if (state.toastTimer) window.clearTimeout(state.toastTimer);
        state.toastTimer = window.setTimeout(() => {
            state.toast.hidden = true;
            state.toastTimer = null;
        }, 3200);
    };

    const setOpen = (open) => {
        state.open = open;
        if (!state.host) return;
        state.host.toggleAttribute('open', open);
        setUnderlyingContentHidden(open);
        setDownloadsNavSelection(open);
        if (state.timer) window.clearInterval(state.timer);
        state.timer = null;
        if (open) {
            post('downloads-list');
            state.timer = window.setInterval(() => post('downloads-list'), 1200);
        }
    };

    const showDownloadsPage = () => {
        if (!state.nativeDownloadsRoute) createPanel();
        setOpen(true);
    };

    const isVisible = (element) => {
        if (!element?.isConnected || element.getClientRects().length === 0) return false;
        const style = getComputedStyle(element);
        const rect = element.getBoundingClientRect();
        return style.display !== 'none'
            && style.visibility !== 'hidden'
            && Number(style.opacity || 1) > 0
            && rect.width > 0
            && rect.height > 0;
    };

    const findActiveLayout = () => Array.from(document.querySelectorAll('[class*="main-nav-bars-container"]'))
        .filter(isVisible)
        .at(-1) || null;

    const findSidebar = () => {
        const layout = findActiveLayout();
        const inLayout = layout?.querySelector('nav[class*="vertical-nav-bar"], nav[class*="vertical-nav"]');
        if (isVisible(inLayout)) return inLayout;
        const visibleNavs = Array.from(document.querySelectorAll('nav[class*="vertical-nav-bar"], nav[class*="vertical-nav"]'))
            .filter(isVisible);
        if (visibleNavs.length > 0) return visibleNavs[visibleNavs.length - 1];
        return Array.from(document.querySelectorAll('nav, aside, div'))
            .filter((element) => {
                const rect = element.getBoundingClientRect();
                return isVisible(element)
                    && rect.left < 24
                    && rect.width >= 36
                    && rect.width <= 180
                    && rect.height >= window.innerHeight * 0.6
                    && element.querySelectorAll('svg').length >= 4;
            })
            .sort((left, right) => left.getBoundingClientRect().width - right.getBoundingClientRect().width)
            .at(0) || null;
    };

    const findContentArea = () => {
        const sidebar = findSidebar();
        const inLayout = sidebar?.parentElement?.querySelector('[class*="nav-content-container"]');
        if (isVisible(inLayout)) return inLayout;
        const layout = findActiveLayout();
        const inActiveLayout = layout?.querySelector('[class*="nav-content-container"]');
        if (isVisible(inActiveLayout)) return inActiveLayout;
        const visibleAreas = Array.from(document.querySelectorAll('[class*="nav-content-container"]'))
            .filter(isVisible);
        return visibleAreas[visibleAreas.length - 1] || null;
    };

    const setDownloadsNavSelection = (open) => {
        if (state.nativeDownloadsRoute) {
            state.previousNavSelection = null;
            return;
        }
        const sidebar = findSidebar();
        if (!sidebar || !state.navLink?.isConnected) return;
        const items = Array.from(sidebar.querySelectorAll('a, button, [role="button"]'));
        if (open) {
            if (state.previousNavSelection === null) {
                state.previousNavSelection = items
                    .filter((item) => item !== state.navLink && (item.classList.contains('selected') || item.hasAttribute('aria-current')))
                    .map((item) => ({
                        element: item,
                        selected: item.classList.contains('selected'),
                        ariaCurrent: item.getAttribute('aria-current'),
                    }));
            }
            items.forEach((item) => {
                if (item !== state.navLink) {
                    item.classList.remove('selected');
                    item.removeAttribute('aria-current');
                }
            });
            state.navLink.classList.add('selected');
            state.navLink.setAttribute('aria-current', 'page');
            return;
        }

        state.navLink.classList.remove('selected');
        if (state.navLink.getAttribute('aria-current') === 'page') state.navLink.removeAttribute('aria-current');
        state.previousNavSelection?.forEach(({ element, selected, ariaCurrent }) => {
            if (!element.isConnected) return;
            element.classList.toggle('selected', selected);
            if (ariaCurrent === null) element.removeAttribute('aria-current');
            else element.setAttribute('aria-current', ariaCurrent);
        });
        state.previousNavSelection = null;
    };

    const setUnderlyingContentHidden = (hidden) => {
        const contentArea = state.contentArea;
        if (!contentArea) return;
        if (hidden) {
            Array.from(contentArea.children).forEach((child) => {
                if (!state.previousContentVisibility.has(child)) {
                    state.previousContentVisibility.set(child, child.style.visibility);
                }
                child.style.visibility = 'hidden';
            });
            return;
        }
        state.previousContentVisibility.forEach((visibility, child) => {
            if (child.isConnected) child.style.visibility = visibility;
        });
        state.previousContentVisibility.clear();
    };

    const updatePanelBounds = (contentArea = state.contentArea) => {
        if (!state.host || !isVisible(contentArea)) return;
        const area = contentArea.getBoundingClientRect();
        const layout = findActiveLayout();
        const sidebar = findSidebar();
        const sidebarRect = isVisible(sidebar) ? sidebar.getBoundingClientRect() : null;
        const horizontalNav = layout?.querySelector('[class*="horizontal-nav-bar"]');
        const horizontalRect = isVisible(horizontalNav) ? horizontalNav.getBoundingClientRect() : null;

        let left = area.left;
        let top = area.top;
        let right = area.right;
        let bottom = area.bottom;
        if (sidebarRect && sidebarRect.height > sidebarRect.width) left = Math.max(left, sidebarRect.right);
        if (sidebarRect && sidebarRect.width >= sidebarRect.height) bottom = Math.min(bottom, sidebarRect.top);
        if (horizontalRect) top = Math.max(top, horizontalRect.bottom);

        left = Math.max(0, Math.min(window.innerWidth, left));
        top = Math.max(0, Math.min(window.innerHeight, top));
        right = Math.max(left, Math.min(window.innerWidth, right));
        bottom = Math.max(top, Math.min(window.innerHeight, bottom));
        state.host.style.left = `${left}px`;
        state.host.style.top = `${top}px`;
        state.host.style.width = `${right - left}px`;
        state.host.style.height = `${bottom - top}px`;
    };

    const addNavLink = () => {
        const sidebar = findSidebar();
        if (!sidebar) return;

        // Keep all route detection and insertion inside Stremio's persistent
        // vertical navigation. Page content can contain its own Settings and
        // Add-ons labels, which must never become the insertion target.
        const candidates = Array.from(sidebar.querySelectorAll('a, button, [role="button"], [title], [aria-label]'));
        const nativeDownloads = candidates.find((element) => {
            const href = element.getAttribute('href') || '';
            if (!/(?:^|[#/])downloads(?:[/?#]|$)/i.test(href)) return false;
            return element.getClientRects().length > 0;
        });
        if (nativeDownloads) {
            state.nativeDownloadsRoute = true;
            sidebar.querySelector('[data-stremio-downloads-nav]')?.remove();
            state.navLink = nativeDownloads.closest('a, button, [role="button"]') || nativeDownloads;
            if (state.open) setOpen(false);
            else if (state.timer) {
                window.clearInterval(state.timer);
                state.timer = null;
            }
            if (state.host) releasePageHost();
            return;
        }
        state.nativeDownloadsRoute = false;
        if (state.navLink?.isConnected && state.navLink.closest('nav[class*="vertical-nav-bar"], nav[class*="vertical-nav"]') === sidebar) {
            return;
        }
        state.navLink?.remove();
        state.navLink = null;
        const labeledSettings = candidates.find((element) => {
            const identity = [
                element.textContent,
                element.title,
                element.getAttribute('aria-label'),
                element.getAttribute('href'),
            ].filter(Boolean).join(' ');
            return /settings/i.test(identity) && element.getClientRects().length > 0;
        });
        const settings = labeledSettings?.closest('a, button, [role="button"]') || labeledSettings;
        const labeledAddons = candidates.find((element) => {
            const identity = [element.textContent, element.title, element.getAttribute('aria-label')]
                .filter(Boolean).join(' ');
            return /add[ -]?ons?/i.test(identity) && element.getClientRects().length > 0;
        });
        const addons = labeledAddons?.closest('a, button, [role="button"]') || labeledAddons;
        const sidebarItems = sidebar ? Array.from(sidebar.querySelectorAll('a, button, [role="button"]')) : [];
        const fallbackTarget = sidebarItems[sidebarItems.length - 1] || sidebar?.lastElementChild || null;
        const insertionTarget = settings?.parentElement
            ? settings
            : addons?.parentElement
                ? addons
            : fallbackTarget;
        if (!insertionTarget?.parentElement) return;

        const download = insertionTarget.cloneNode(true);
        download.removeAttribute('aria-current');
        download.classList.remove('selected');
        if (download instanceof HTMLAnchorElement) download.href = '#';
        download.title = 'Downloads';
        download.setAttribute('aria-label', 'Downloads');
        download.dataset.stremioDownloadsNav = 'true';
        const oldIcon = download.querySelector('svg');
        const icon = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
        if (oldIcon?.getAttribute('class')) icon.setAttribute('class', oldIcon.getAttribute('class'));
        icon.setAttribute('viewBox', '0 0 24 24');
        icon.setAttribute('fill', 'none');
        icon.setAttribute('stroke', 'currentColor');
        icon.setAttribute('stroke-width', '2');
        icon.setAttribute('stroke-linecap', 'round');
        icon.setAttribute('stroke-linejoin', 'round');
        icon.innerHTML = '<path d="M12 3v12m0 0 5-5m-5 5-5-5M5 21h14"/>';
        const label = download.querySelector('[class*="label"]');
        download.replaceChildren(icon);
        if (label) {
            label.textContent = 'Downloads';
            download.append(label);
        } else if (insertionTarget.textContent.trim()) {
            download.append(node('span', '', 'Downloads'));
        }
        download.addEventListener('click', (event) => {
            event.preventDefault();
            event.stopPropagation();
            showDownloadsPage();
        });
        if (settings?.parentElement) {
            settings.parentElement.insertBefore(download, settings);
        } else {
            insertionTarget.parentElement.insertBefore(download, insertionTarget.nextSibling);
        }
        state.navLink = download;
        state.navLink.classList.toggle('selected', state.open);
    };

    const isTorrent = (value) => value && typeof value.infoHash === 'string' && Number.isInteger(value.fileIdx) && value.fileIdx >= 0;

    const streamProps = (element) => {
        const key = Object.keys(element).find((name) => name.startsWith('__reactFiber$'));
        let fiber = key ? element[key] : null;
        const props = [];
        let stream = null;
        let owner = null;
        for (let depth = 0; fiber && depth < 36; depth++, fiber = fiber.return) {
            const value = fiber.memoizedProps;
            if (!value || typeof value !== 'object') continue;
            props.push(value);
            if (!stream && isTorrent(value.stream)) {
                stream = value.stream;
                owner = value;
            }
            if (!stream && isTorrent(value)) stream = value;
        }
        return stream ? { stream, props, owner } : null;
    };

    const currentMedia = async () => {
        if (typeof window.core?.getState !== 'function') return {};
        let timeout;
        try {
            const details = await Promise.race([
                window.core.getState('meta_details'),
                new Promise((resolve) => { timeout = window.setTimeout(() => resolve(null), 1500); }),
            ]);
            if (!details) return {};
            const content = details?.metaItem?.content;
            const meta = content?.type === 'Ready'
                ? content.content
                : details?.metaItem?.name ? details.metaItem : null;
            const videoId = details?.selected?.streamPath?.id;
            const video = Array.isArray(meta?.videos)
                ? meta.videos.find((item) => item.id === videoId) || null
                : null;
            return { meta, video };
        } catch (_) {
            return {};
        } finally {
            if (timeout) window.clearTimeout(timeout);
        }
    };

    const parseEpisodeMetadata = (value) => {
        if (typeof value !== 'string') return null;
        for (const line of value.split(/\r?\n/)) {
            const match = /(S(\d{1,2})E(\d{1,3}))/i.exec(line);
            if (!match) continue;
            const season = Number(match[2]);
            const episode = Number(match[3]);
            const seriesTitle = line.slice(0, match.index).replace(/[._-]+/g, ' ').trim();
            const remainder = line.slice(match.index + match[1].length).replace(/^[\s._-]+/, '');
            const candidate = remainder.split(/[._]/)[0]?.trim();
            const episodeTitle = candidate && !/^(480p|720p|1080p|2160p|web|web-dl|webrip|hdtv|bluray|x26[45]|h26[45]|aac|dts)$/i.test(candidate)
                ? candidate
                : `Episode ${String(episode).padStart(2, '0')}`;
            if (seriesTitle) return { seriesTitle, season, episode, episodeTitle };
        }
        return null;
    };

    const downloadInput = async ({ stream, props, owner }) => {
        const current = await currentMedia();
        const propMeta = props.map((value) => value.metaItem || value.meta).find((value) => value && typeof value === 'object') || null;
        const firstString = (values) => values.find((value) => typeof value === 'string' && value.trim().length > 0) || null;
        const meta = current.meta || propMeta;
        const metaTitle = firstString([meta?.name, meta?.title]);
        const mediaTitle = firstString([
            current.video ? meta?.name : null,
            current.video ? meta?.title : null,
            owner?.mediaTitle,
            ...props.map((value) => value.mediaTitle),
            metaTitle,
        ]);
        const description = stream.description || '';
        const parsedEpisode = parseEpisodeMetadata(description);
        const explicitMediaType = props
            .map((value) => value.mediaType)
            .find((value) => value === 'movie' || value === 'series' || value === 'episode')
            || owner?.mediaType;
        const type = current.video ? 'episode' : current.meta?.type
            || explicitMediaType
            || props.map((value) => value.type).find((value) => value === 'movie' || value === 'series' || value === 'episode')
            || 'movie';
        const isEpisode = Boolean(current.video)
            || type === 'episode'
            || Number.isInteger(owner?.episode)
            || Boolean(parsedEpisode);
        const episodeTitle = firstString([
            owner?.episodeTitle,
            ...props.map((value) => value.episodeTitle),
            current.video?.title,
            current.video?.name,
            current.video?.id,
            parsedEpisode?.episodeTitle,
        ]);
        const title = isEpisode
            ? episodeTitle || mediaTitle || stream.name || 'Untitled download'
            : mediaTitle || metaTitle || stream.name || 'Untitled download';
        const poster = firstString([
            current.video ? meta?.poster : null,
            owner?.poster,
            ...props.map((value) => value.poster),
            meta?.poster,
        ]);
        const addonName = firstString([owner?.addonName, ...props.map((value) => value.addonName)]) || stream.name || null;
        const season = current.video?.season ?? props.map((value) => value.season).find(Number.isInteger) ?? parsedEpisode?.season ?? null;
        const episode = current.video?.episode ?? props.map((value) => value.episode).find(Number.isInteger) ?? parsedEpisode?.episode ?? null;
        return {
            infoHash: stream.infoHash,
            fileIdx: stream.fileIdx,
            sources: Array.isArray(stream.sources) ? stream.sources : [],
            title,
            seriesTitle: isEpisode ? mediaTitle || metaTitle || parsedEpisode?.seriesTitle || null : null,
            mediaType: isEpisode ? 'episode' : type,
            poster,
            season: Number.isInteger(season) ? season : null,
            episode: Number.isInteger(episode) ? episode : null,
            streamName: stream.name || null,
            addonName,
            description: description || null,
        };
    };

    const isEpisodeTask = (task) => task.mediaType === 'episode' || Boolean(task.seriesTitle);
    const seasonLabel = (season) => season === 0
        ? 'Specials'
        : Number.isInteger(season) ? `Season ${String(season).padStart(2, '0')}` : 'Episodes';
    const compareEpisodes = (left, right) => {
        const seasonOrder = (Number.isInteger(left.season) ? left.season : Number.MAX_SAFE_INTEGER)
            - (Number.isInteger(right.season) ? right.season : Number.MAX_SAFE_INTEGER);
        if (seasonOrder !== 0) return seasonOrder;
        const episodeOrder = (Number.isInteger(left.episode) ? left.episode : Number.MAX_SAFE_INTEGER)
            - (Number.isInteger(right.episode) ? right.episode : Number.MAX_SAFE_INTEGER);
        return episodeOrder || String(left.title).localeCompare(String(right.title));
    };

    const episodePlaylistFor = (task) => {
        const seriesTitle = typeof task.seriesTitle === 'string' ? task.seriesTitle.trim() : '';
        if (!seriesTitle) return [task];
        const seriesKey = seriesTitle.toLocaleLowerCase();
        const episodes = (state.snapshot?.tasks || [])
            .filter((item) => isEpisodeTask(item)
                && item.status === 'completed'
                && item.fileUrl
                && String(item.seriesTitle || '').trim().toLocaleLowerCase() === seriesKey)
            .sort(compareEpisodes);
        if (!episodes.some((item) => item.id === task.id)) episodes.push(task);
        return episodes.sort(compareEpisodes);
    };

    const isPlayerRoute = () => /^#\/player(?:\/|$)/.test(window.location.hash);

    const releasePlayerPlaylistControls = () => {
        state.playerPlaylistHost?.remove();
        if (state.playerPlaylistPosition?.element.isConnected) {
            state.playerPlaylistPosition.element.style.position = state.playerPlaylistPosition.value;
        }
        state.playerPlaylistHost = null;
        state.playerPlaylistRoot = null;
        state.playerPlaylistSignature = null;
        state.playerPlaylistPosition = null;
    };

    const playerElementWithClass = (parent, fragment) => {
        const matches = (element) => Array.from(element?.classList || [])
            .some((className) => className.includes(fragment));
        if (matches(parent)) return parent;
        return Array.from(parent?.querySelectorAll('[class]') || []).find(matches);
    };

    const updatePlayerPlaylistControls = () => {
        const playlist = state.downloadPlaylist;
        if (!playlist || !isPlayerRoute() || !document.body) {
            releasePlayerPlaylistControls();
            return;
        }

        const player = playerElementWithClass(document, 'player-container');
        const controlLayer = playerElementWithClass(player, 'control-bar-layer');
        const controlBar = playerElementWithClass(controlLayer, 'control-bar-container');
        const buttonsContainer = playerElementWithClass(controlBar, 'control-bar-buttons-container');
        const task = playlist.tasks[playlist.index];
        if (!task || !controlBar || !buttonsContainer) {
            releasePlayerPlaylistControls();
            return;
        }

        if (!state.playerPlaylistHost?.isConnected || state.playerPlaylistHost.parentElement !== buttonsContainer) {
            releasePlayerPlaylistControls();
            if (window.getComputedStyle(buttonsContainer).position === 'static') {
                state.playerPlaylistPosition = { element: buttonsContainer, value: buttonsContainer.style.position };
                buttonsContainer.style.position = 'relative';
            }
            const host = document.createElement('div');
            host.id = 'stremio-download-playlist-controls';
            host.style.cssText = 'position:absolute;top:0;left:50%;transform:translateX(-50%);z-index:2;height:4rem;pointer-events:none;';
            const shadow = host.attachShadow({ mode: 'open' });
            const stylesheet = node('style');
            stylesheet.textContent = `
                :host { all: initial; display: block; height: 4rem; color: var(--player-foreground-color, #fff); font-family: system-ui, sans-serif; }
                .row { display: flex; align-items: center; justify-content: center; gap: .25rem; height: 4rem; pointer-events: none; }
                button { display: flex; flex: none; align-items: center; justify-content: center; width: 4rem; height: 4rem; padding: 0; border: 0; border-radius: .75rem; color: inherit; background: transparent; font: inherit; font-size: 2.4rem; line-height: 1; cursor: pointer; pointer-events: auto; transition: background-color 150ms ease; }
                button:hover:not(:disabled), button:focus-visible { background: var(--surface-background-color, rgba(255,255,255,.14)); }
                button:focus-visible { outline: 2px solid rgba(255,255,255,.8); outline-offset: 1px; }
                button:disabled { cursor: default; opacity: .42; }
            `;
            const root = node('div', 'row');
            root.setAttribute('role', 'group');
            root.setAttribute('aria-label', 'Episode navigation');
            shadow.append(stylesheet, root);
            buttonsContainer.append(host);
            state.playerPlaylistHost = host;
            state.playerPlaylistRoot = root;
        }

        const signature = `${playlist.index}:${playlist.tasks.length}:${playlist.advancing ? 1 : 0}`;
        if (signature === state.playerPlaylistSignature) return;

        const makeButton = (label, title, onClick, disabled = false) => {
            const button = node('button', '', label);
            button.type = 'button';
            button.title = title;
            button.setAttribute('aria-label', title);
            button.disabled = disabled || playlist.advancing;
            button.addEventListener('click', onClick);
            return button;
        };
        const previous = makeButton('‹', 'Previous downloaded episode', () => {
            void advanceDownloadPlaylist(playlist.index - 1);
        }, playlist.index === 0);
        const next = makeButton('›', 'Next downloaded episode', () => {
            void advanceDownloadPlaylist(playlist.index + 1);
        }, playlist.index >= playlist.tasks.length - 1);
        state.playerPlaylistRoot.replaceChildren(previous, next);
        state.playerPlaylistSignature = signature;
    };

    const encodeDownload = async (task) => {
        if (!task.fileUrl) throw new Error('The completed file is missing from disk');
        const deadline = Date.now() + 10000;
        while (typeof window.core?.encodeStream !== 'function') {
            if (Date.now() >= deadline) throw new Error('The Stremio player is not ready');
            await new Promise((resolve) => window.setTimeout(resolve, 100));
        }
        const encoded = await window.core.encodeStream({
            name: task.fileName || task.title,
            description: task.description || '',
            url: task.fileUrl,
        });
        if (typeof encoded !== 'string') throw new Error('Stremio could not open the local file');
        return encoded;
    };

    const openDownloadedTask = (task, encoded) => {
        const playerHash = `#/player/${encodeURIComponent(encoded)}`;
        state.downloadPlayback = { id: task.id, hash: playerHash };
        post('downloads-playback-start', { id: task.id });
        setOpen(false);
        window.location.hash = playerHash;
        updatePlayerPlaylistControls();
    };

    const advanceDownloadPlaylist = async (index) => {
        const playlist = state.downloadPlaylist;
        if (!playlist || playlist.advancing || index < 0 || index >= playlist.tasks.length) return;
        const task = playlist.tasks[index];
        playlist.advancing = true;
        playlist.message = null;
        updatePlayerPlaylistControls();
        try {
            const encoded = await encodeDownload(task);
            if (state.downloadPlaylist !== playlist) return;
            playlist.index = index;
            openDownloadedTask(task, encoded);
        } catch (error) {
            if (state.downloadPlaylist === playlist) {
                playlist.message = `Could not open episode: ${error?.message || error}`;
            }
        } finally {
            if (state.downloadPlaylist === playlist) {
                playlist.advancing = false;
                updatePlayerPlaylistControls();
            }
        }
    };

    const playDownload = async (task, playlistTasks = episodePlaylistFor(task)) => {
        if (state.openingDownloadId) return;
        state.openingDownloadId = task.id;
        showToast('Opening downloaded file…');
        try {
            const encoded = await encodeDownload(task);
            const episodes = playlistTasks.filter((item) => isEpisodeTask(item)
                && item.status === 'completed'
                && item.fileUrl)
                .sort(compareEpisodes);
            if (!episodes.some((item) => item.id === task.id)) episodes.push(task);
            episodes.sort(compareEpisodes);
            const index = episodes.findIndex((item) => item.id === task.id);
            state.downloadPlaylist = isEpisodeTask(task) && task.seriesTitle
                ? { tasks: episodes, index: Math.max(0, index), advancing: false, message: null }
                : null;
            openDownloadedTask(task, encoded);
        } catch (error) {
            state.error = `Could not open download: ${error?.message || error}`;
            render();
        } finally {
            state.openingDownloadId = null;
        }
    };

    const handleDownloadPlaybackEnded = (reason) => {
        const playlist = state.downloadPlaylist;
        if (!playlist || playlist.advancing || reason !== 'eof') return;
        if (playlist.index + 1 < playlist.tasks.length) {
            void advanceDownloadPlaylist(playlist.index + 1);
        } else {
            state.downloadPlaylist = null;
            releasePlayerPlaylistControls();
        }
    };

    const renderTask = (task, groupedEpisode = false) => {
        const item = node('article', 'item');
        if (task.poster) {
            const poster = node('img', 'poster');
            poster.src = task.poster;
            poster.alt = '';
            item.append(poster);
        } else {
            item.append(node('div', 'poster'));
        }
        const details = node('div', 'details');
        const episodeLabel = task.season != null && task.episode != null ? `S${String(task.season).padStart(2, '0')}E${String(task.episode).padStart(2, '0')} · ` : '';
        const title = groupedEpisode
            ? `${episodeLabel}${task.title}`
            : `${episodeLabel}${task.seriesTitle ? `${task.seriesTitle} · ` : ''}${task.title}`;
        details.append(node('h2', 'title', title));
        const status = String(task.status || 'queued');
        const kind = task.mediaType === 'episode' ? 'Episode' : task.mediaType === 'series' ? 'Series' : 'Movie';
        const info = node('div', 'metadata', `${kind} · ${status[0].toUpperCase()}${status.slice(1)} · ${formatBytes(task.downloaded)} / ${formatBytes(task.total)}${status === 'downloading' ? ` · ${formatBytes(task.speed)}/s` : ''}`);
        details.append(info);
        const quality = qualityLabel(task);
        if (quality) details.append(node('div', 'metadata quality', quality));
        const resumePosition = Number.isFinite(task.playbackPosition) && task.playbackPosition >= 10
            ? formatPlaybackTime(task.playbackPosition)
            : null;
        if (status === 'completed' && resumePosition) {
            details.append(node('div', 'metadata', `Resume position · ${resumePosition}`));
        }
        if (status === 'completed' && !task.fileUrl) {
            details.append(node('div', 'task-error', 'Completed file is missing from disk.'));
        }
        if (status !== 'completed') {
            const progress = document.createElement('progress');
            progress.max = 100;
            progress.value = task.total > 0 ? Math.min(100, task.downloaded / task.total * 100) : 0;
            progress.setAttribute('aria-label', `${Math.round(progress.value)}% downloaded`);
            details.append(progress);
        }
        if (task.error) details.append(node('div', 'task-error', task.error));
        item.append(details);
        const actions = node('div', 'item-actions');
        const addAction = (label, method) => {
            const button = node('button', 'button', label);
            button.type = 'button';
            button.addEventListener('click', () => post(method, { id: task.id }));
            actions.append(button);
        };
        if (status === 'downloading') addAction('Pause', 'downloads-pause');
        if (status === 'paused' || status === 'failed') addAction('Resume', 'downloads-resume');
        if (status !== 'completed') addAction('Cancel', 'downloads-cancel');
        if (status === 'completed') {
            const play = node('button', 'button', resumePosition ? `Resume · ${resumePosition}` : 'Play');
            play.type = 'button';
            play.disabled = !task.fileUrl;
            play.addEventListener('click', () => playDownload(task));
            actions.append(play);
            addAction('Delete', 'downloads-delete');
        }
        item.append(actions);
        return item;
    };

    const groupEpisodeTasks = (tasks) => {
        const seriesGroups = new Map();
        tasks.forEach((task) => {
            const title = typeof task.seriesTitle === 'string' && task.seriesTitle.trim()
                ? task.seriesTitle.trim()
                : 'Unknown series';
            const key = title.toLocaleLowerCase();
            if (!seriesGroups.has(key)) seriesGroups.set(key, { key, title, seasons: new Map() });
            const group = seriesGroups.get(key);
            const seasonKey = Number.isInteger(task.season) ? String(task.season) : 'unknown';
            if (!group.seasons.has(seasonKey)) {
                group.seasons.set(seasonKey, { season: Number.isInteger(task.season) ? task.season : null, tasks: [] });
            }
            group.seasons.get(seasonKey).tasks.push(task);
        });

        return Array.from(seriesGroups.values())
            .sort((left, right) => left.title.localeCompare(right.title))
            .map((group) => ({
                ...group,
                seasons: Array.from(group.seasons.values())
                    .sort((left, right) => (left.season ?? Number.MAX_SAFE_INTEGER) - (right.season ?? Number.MAX_SAFE_INTEGER))
                    .map((season) => ({
                        ...season,
                        tasks: season.tasks.sort(compareEpisodes),
                    })),
            }));
    };

    const renderSeriesEntry = (group) => {
        const tasks = group.seasons.flatMap((season) => season.tasks);
        const completed = tasks.filter((task) => task.status === 'completed').length;
        const entry = node('article', 'series-entry');
        const open = node('button', 'series-open');
        open.type = 'button';
        open.setAttribute('aria-label', `Open ${group.title}`);
        const posterUrl = tasks.find((task) => task.poster)?.poster;
        if (posterUrl) {
            const poster = node('img', 'series-poster');
            poster.src = posterUrl;
            poster.alt = '';
            open.append(poster);
        }
        const details = node('span', 'series-entry-details');
        details.append(node('span', 'series-heading', group.title));
        details.append(node('span', 'series-count', `${tasks.length} ${tasks.length === 1 ? 'episode' : 'episodes'} · ${completed} completed`));
        open.append(details);
        open.addEventListener('click', () => {
            state.selectedSeriesKey = group.key;
            state.list.scrollTop = 0;
            render();
        });
        entry.append(open);
        return entry;
    };

    const renderSeriesEpisodes = (group) => {
        const content = node('section', 'series-content');
        const downloadedEpisodes = group.seasons
            .flatMap((season) => season.tasks)
            .filter((task) => task.status === 'completed' && task.fileUrl)
            .sort(compareEpisodes);
        if (downloadedEpisodes.length > 0 && group.title !== 'Unknown series') {
            const playAll = node('button', 'button series-play-all', `Play downloaded episodes (${downloadedEpisodes.length})`);
            playAll.type = 'button';
            playAll.addEventListener('click', () => playDownload(downloadedEpisodes[0], downloadedEpisodes));
            content.append(playAll);
        }
        group.seasons.forEach(({ season, tasks: episodes }) => {
            const seasonSection = node('section', 'season-group');
            seasonSection.append(node('h2', 'season-heading', seasonLabel(season)));
            const episodeList = node('div', 'season-list');
            episodes.forEach((task) => episodeList.append(renderTask(task, true)));
            seasonSection.append(episodeList);
            content.append(seasonSection);
        });
        return content;
    };

    const attachDownloadActions = () => {
        if (state.nativeDownloadsRoute) return;
        const candidates = document.querySelectorAll('a, button, [role="button"], [tabindex]');
        candidates.forEach((root) => {
            if (root.dataset.stremioDownloadAction) return;
            const hasDownloadAction = Array.from(root.querySelectorAll('[aria-label], [title]'))
                .some((element) => /^(download|download video)$/i.test(`${element.getAttribute('aria-label') || ''}`.trim())
                    || /^(download|download video)$/i.test(`${element.getAttribute('title') || ''}`.trim()));
            if (hasDownloadAction) return;
            const play = root.querySelector?.('[aria-hidden="true"]');
            if (!play || !streamProps(root)) return;
            const action = play.cloneNode(false);
            action.removeAttribute('aria-hidden');
            action.dataset.stremioDownloadAction = 'true';
            action.setAttribute('role', 'button');
            action.setAttribute('tabindex', '0');
            action.setAttribute('title', 'Download');
            action.setAttribute('aria-label', 'Download');
            action.innerHTML = '<svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3v12m0 0 5-5m-5 5-5-5M5 21h14"/></svg>';
            action.style.cursor = 'pointer';
            action.style.color = 'var(--primary-foreground-color, #fff)';
            const startDownload = async (event) => {
                event.preventDefault();
                event.stopPropagation();
                event.stopImmediatePropagation();
                const data = streamProps(root);
                if (!data) {
                    showToast('Could not read this torrent stream');
                    return;
                }
                showToast('Preparing download…');
                try {
                    const input = await downloadInput(data);
                    showToast(post('downloads-add', input) ? 'Added to Downloads' : 'Could not start the download');
                } catch (error) {
                    state.error = `Could not read stream metadata: ${error?.message || error}`;
                    showToast('Could not start the download');
                    render();
                }
            };
            action.addEventListener('click', startDownload);
            action.addEventListener('keydown', (event) => {
                if (event.key === 'Enter' || event.key === ' ') startDownload(event);
            });
            play.before(action);
            root.dataset.stremioDownloadAction = 'true';
        });
    };

    const render = () => {
        if (!state.list) return;
        state.location.textContent = `Download location: ${state.snapshot?.location || '—'}`;
        if (state.concurrencySelect) {
            state.concurrencySelect.value = String(state.snapshot?.maxConcurrentDownloads || 3);
        }
        state.storage.textContent = `Storage used: ${formatBytes(state.snapshot?.storageUsed)}   ·   Free space: ${formatBytes(state.snapshot?.availableBytes)}`;
        state.errorNode.textContent = state.error || '';
        state.title.textContent = 'Downloads';
        state.backButton.hidden = true;
        const scrollTop = state.list.scrollTop;
        state.list.replaceChildren();
        const tasks = state.snapshot?.tasks || [];
        if (!tasks.length) {
            state.selectedSeriesKey = null;
            state.list.append(node('div', 'empty', 'No downloads yet. Choose Download on a torrent stream to start one.'));
            return;
        }
        const movies = tasks.filter((task) => !isEpisodeTask(task))
            .sort((left, right) => String(left.title).localeCompare(String(right.title)));
        const episodes = tasks.filter(isEpisodeTask);
        const seriesGroups = groupEpisodeTasks(episodes);
        const selectedSeries = seriesGroups.find((group) => group.key === state.selectedSeriesKey);
        if (state.selectedSeriesKey && !selectedSeries) state.selectedSeriesKey = null;
        if (selectedSeries) {
            state.title.textContent = selectedSeries.title;
            state.backButton.hidden = false;
            state.list.append(renderSeriesEpisodes(selectedSeries));
            state.list.scrollTop = scrollTop;
            return;
        }
        movies.forEach((task) => state.list.append(renderTask(task)));
        if (seriesGroups.length > 0) {
            const seriesRoot = node('section', 'series-root');
            seriesRoot.append(node('h2', 'series-root-heading', 'Series'));
            const seriesList = node('div', 'series-list');
            seriesGroups.forEach((group) => seriesList.append(renderSeriesEntry(group)));
            seriesRoot.append(seriesList);
            state.list.append(seriesRoot);
        }
        state.list.scrollTop = scrollTop;
    };

    window.ipc.addEventListener('message', (event) => {
        try {
            const message = typeof event.data === 'string' ? JSON.parse(event.data) : event.data;
            const [name, value] = message?.args || [];
            if (name === 'downloads-updated') {
                state.snapshot = value;
                state.error = null;
                render();
            } else if (name === 'downloads-error') {
                state.error = value?.message || 'Downloads request failed';
                render();
            } else if (name === 'mpv-event-ended') {
                handleDownloadPlaybackEnded(value?.reason);
            }
        } catch (_) {
            // Other Stremio IPC messages use the same channel.
        }
    });

    const initialize = () => {
        if (!document.body) return;
        addNavLink();
        if (!state.nativeDownloadsRoute) {
            createPanel();
            addNavLink();
            if (state.open) {
                setUnderlyingContentHidden(true);
                setDownloadsNavSelection(true);
            }
        }
        attachDownloadActions();
    };
    document.addEventListener('click', (event) => {
        if (!state.open) return;
        const target = event.target instanceof Element ? event.target : null;
        if (!target || target.closest('[data-stremio-downloads-nav]')) return;
        if (findSidebar()?.contains(target)) {
            state.selectedSeriesKey = null;
            setOpen(false);
            return;
        }
        if (target.closest('a')) setOpen(false);
    }, true);
    const observer = new MutationObserver(() => {
        initialize();
        updatePlayerPlaylistControls();
    });
    const syncDownloadPlaylistRoute = () => {
        if (state.downloadPlayback && window.location.hash !== state.downloadPlayback.hash) {
            post('downloads-playback-stop', { id: state.downloadPlayback.id });
            state.downloadPlayback = null;
            state.downloadPlaylist = null;
            releasePlayerPlaylistControls();
        } else if (!isPlayerRoute()) {
            state.downloadPlaylist = null;
        }
        updatePlayerPlaylistControls();
    };
    window.addEventListener('hashchange', syncDownloadPlaylistRoute);
    window.addEventListener('resize', () => updatePanelBounds());
    window.addEventListener('scroll', () => updatePanelBounds(), true);
    const waitForDocument = () => {
        if (!document.documentElement) {
            window.setTimeout(waitForDocument, 20);
            return;
        }
        observer.observe(document.documentElement, { childList: true, subtree: true });
        initialize();
    };
    waitForDocument();
    window.addEventListener('keydown', (event) => {
        if (event.key === 'Escape' && state.open) setOpen(false);
    });
})();
