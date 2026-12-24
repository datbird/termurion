// cross-origin-guard.js: a frame whose origin is not the top page's gets no notifications and no
// location. WebKitGTK names no frame in a permission request, so it is refused in the frame itself,
// before the page's scripts run.
(function () {
    'use strict';
    if (window === window.top) {
        return;
    }
    try {
        if (window.top.location.origin === window.origin) {
            return;
        }
    } catch (e) {
        // Another origin: reading the top page's location throws.
    }
    const lock = (target, name, value) => {
        try {
            Object.defineProperty(target, name, { value: value, writable: false, configurable: false });
        } catch (e) {
        }
    };
    class Notification extends EventTarget {
        static get permission() {
            return 'denied';
        }
        static requestPermission(callback) {
            const answer = Promise.resolve('denied');
            if (typeof callback === 'function') {
                answer.then(callback);
            }
            return answer;
        }
        constructor() {
            super();
            setTimeout(() => {
                const event = new Event('error');
                this.dispatchEvent(event);
                if (typeof this.onerror === 'function') {
                    this.onerror(event);
                }
            }, 0);
        }
        close() {}
    }
    lock(window, 'Notification', Notification);
    const refuse = (success, error) => {
        if (typeof error === 'function') {
            setTimeout(() => error({ code: 1, message: 'User denied Geolocation', PERMISSION_DENIED: 1, POSITION_UNAVAILABLE: 2, TIMEOUT: 3 }), 0);
        }
    };
    if (window.Geolocation) {
        lock(window.Geolocation.prototype, 'getCurrentPosition', refuse);
        lock(window.Geolocation.prototype, 'watchPosition', (success, error) => {
            refuse(success, error);
            return 0;
        });
    }
})();
