const createIpc = () => {
    let listeners = [];

    const dispatch = (data) => {
        listeners.slice().forEach((listener) => {
            if (typeof listener !== 'function') return;
            try {
                listener({ data });
            } catch (error) {
                console.error('Stremio IPC message listener failed', error);
            }
        });
    };

    // WebKit evaluates native scripts in the page world while user scripts
    // may have a separate JavaScript global. A DOM event crosses that boundary
    // reliably without exposing an app-specific global on the hosted page.
    window.addEventListener('stremio-shell-message', (event) => dispatch(event.detail));
    globalThis.__stremioShellPostMessage = dispatch;

    const postMessage = (data) => {
        globalThis.webkit.messageHandlers.ipc.postMessage(data);
    };

    const addEventListener = (name, listener) => {
        if (name !== 'message')
            throw Error('Unsupported event');

        if (typeof listener !== 'function')
            return;

        listeners.push(listener);
    };

    const removeEventListener = (name, listener) => {
        if (name !== 'message')
            throw Error('Unsupported event');

        listeners = listeners.filter((it) => it !== listener);
    };

    return {
        postMessage,
        addEventListener,
        removeEventListener,
    };
};

window.ipc = createIpc();

// Backward compatibility
window.qt = {
    webChannelTransport: {
        send: window.ipc.postMessage,
    },
};

globalThis.chrome = {
    webview: {
        postMessage: window.ipc.postMessage,
        addEventListener: (name, listener) => {
            window.ipc.addEventListener(name, listener);
        },
        removeEventListener: (name, listener) => {
            window.ipc.removeEventListener(name, listener);
        },
    },
};

window.ipc.addEventListener('message', (message) => {
    const onmessage = window.qt?.webChannelTransport?.onmessage;
    if (typeof onmessage === 'function') {
        try {
            onmessage(message);
        } catch (error) {
            console.error('Stremio WebChannel message handler failed', error);
        }
    }
});

window.stremio_server_ipc_key = "LINUX";

console.log('IPC script injected');
