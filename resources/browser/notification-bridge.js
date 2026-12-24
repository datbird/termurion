// notification-bridge.js
// JavaScript bridge for Web Notifications API in WKWebView
// Overrides the native Notification API to bridge to native notifications

(function() {
    'use strict';
    // Generate a cryptographically secure random token for this session
    // This token must be included in all callbacks from native code
    const sessionSecret = "{{SECRET}}";

    // Sends a message to the app, or is null if the app's message handler is missing. Every
    // message carries the session secret, and this script runs before the page's scripts, but the
    // page can later replace postMessage on the handler's prototype or window.webkit itself and so
    // receive every message. The handler's postMessage is bound to it now, and the bound function
    // is called directly, which looks nothing up on any object the page can change.
    const bridgeHandler = (window.webkit && window.webkit.messageHandlers &&
                           window.webkit.messageHandlers.iTermNotification) || null;
    const post = bridgeHandler ?
        Function.prototype.bind.call(bridgeHandler.postMessage, bridgeHandler) : null;

    // Skip the Notification polyfill in challenge frames so the probe
    // sees the unmodified native Notification surface. We recompute the
    // challenge-frame test here rather than reading a window flag,
    // because any such flag would itself be a detectable fingerprint.
    const installs = !({{INCLUDE:challenge-frame-detection.js}});
    // Tell the app, before any page script runs, whether this script installs itself in this
    // document. Where it does not, the page can define the handler object itself, so the app
    // calls the main frame unasked only after this report said installed. The message has no
    // prototype for the reason given above.
    if (post) {
        try {
            post({ __proto__: null, type: 'scriptLoaded', installed: installs, sessionSecret: sessionSecret });
        } catch (error) {
        }
    }
    if (!installs) {
        return;
    }
    try {
        // Store original Notification if it exists
        const originalNotification = window.Notification;

        // The constructor uses these three as they were before any page script ran. A page that
        // replaces any other built-in changes only how its own notifications behave.
        const NativeEventTarget = window.EventTarget;
        const constructObject = Reflect.construct;
        // macOS 11 has no structuredClone: a JSON copy stands in, and what it cannot carry throws.
        const cloneStructured = window.structuredClone || (value => {
            if (typeof value === 'function' || typeof value === 'symbol') {
                throw new DOMException('The object can not be cloned.', 'DataCloneError');
            }
            return value === null || typeof value !== 'object' ? value : JSON.parse(JSON.stringify(value));
        });

        // Permission state - will be updated by native code
        let permissionState = 'default';

        // Pending permission requests
        const pendingPermissionRequests = new Map();
        let requestId = 0;

        // Active notifications - keyed by ID, with tag tracking. A Map keeps the order they were
        // added in, so the first entry is the oldest.
        const activeNotifications = new Map();
        const notificationsByTag = new Map();

        // The most kept; posting one more forgets the oldest (the app removes its banner).
        const maximumNumberOfNotifications = {{MAXIMUM_NOTIFICATIONS}};

        // Forgets the oldest without telling the app or firing its close event.
        function forgetOldestNotification() {
            const oldestId = activeNotifications.keys().next().value;
            const oldest = activeNotifications.get(oldestId);
            activeNotifications.delete(oldestId);
            if (oldest.tag && notificationsByTag.get(oldest.tag) === oldestId) {
                notificationsByTag.delete(oldest.tag);
            }
        }

        // IDs must not repeat across tabs, frames or page loads: each run of this script picks a
        // random token that prefixes them.
        const notificationIdToken = Array.from(crypto.getRandomValues(new Uint8Array(16)),
                                               b => b.toString(16).padStart(2, '0')).join('');
        let notificationCounter = 0;
        function generateNotificationId() {
            return 'iterm_notification_' + notificationIdToken + '_' + (++notificationCounter);
        }

        // Validate permission string
        function validatePermission(permission) {
            return ['default', 'denied', 'granted'].includes(permission) ? permission : 'denied';
        }

        // The absolute form of a URL, or '' when it is not given or not valid.
        function resolvedURL(value) {
            if (value === undefined) {
                return '';
            }
            try {
                return new URL(String(value), document.baseURI).href;
            } catch (e) {
                return '';
            }
        }

        function vibrationPattern(value) {
            if (value === undefined) {
                return [];
            }
            if (value !== null && typeof value === 'object') {
                return Array.from(value, duration => Number(duration) >>> 0);
            }
            return [Number(value) >>> 0];
        }

        function notificationTimestamp(value) {
            if (value === undefined) {
                return Date.now();
            }
            const number = Number(value);
            return Number.isFinite(number) ? Math.trunc(number) : 0;
        }

        const notificationEventTypes = ['show', 'click', 'close', 'error'];

        // Custom Notification constructor. Each notification is a real EventTarget, so the events
        // it dispatches have it as their target.
        function iTermNotification(title, options = {}) {
            // Enforce 'new' usage
            if (!new.target) {
                throw new TypeError("Failed to construct 'Notification': Please use the 'new' operator, this DOM object constructor cannot be called as a function.");
            }

            // Validate title
            if (arguments.length === 0) {
                throw new TypeError("Failed to construct 'Notification': 1 argument required, but only 0 present.");
            }

            // Everything that can make the constructor throw comes before anything is posted.
            const direction = options.dir === undefined ? 'auto' : String(options.dir);
            if (!['auto', 'ltr', 'rtl'].includes(direction)) {
                throw new TypeError("Failed to construct 'Notification': The provided value '" + direction +
                                    "' is not a valid enum value of type NotificationDirection.");
            }
            const data = cloneStructured(options.data === undefined ? null : options.data);

            const notification = constructObject(NativeEventTarget, [], new.target);

            // Store notification properties
            notification.title = String(title);
            notification.body = options.body ? String(options.body).substring(0, 1000) : ''; // Limit length
            notification.icon = options.icon ? String(options.icon).substring(0, 500) : '';
            notification.tag = options.tag ? String(options.tag).substring(0, 100) : '';
            notification.silent = Boolean(options.silent);

            // The other standard attributes are read-only. The descriptors have no prototype, so
            // nothing the page put on Object.prototype is read from them.
            const readOnly = value => ({ __proto__: null, value: value, writable: false, enumerable: true, configurable: false });
            Object.defineProperties(notification, {
                __proto__: null,
                dir: readOnly(direction),
                lang: readOnly(options.lang === undefined ? '' : String(options.lang)),
                image: readOnly(resolvedURL(options.image)),
                badge: readOnly(resolvedURL(options.badge)),
                vibrate: readOnly(Object.freeze(vibrationPattern(options.vibrate))),
                timestamp: readOnly(notificationTimestamp(options.timestamp)),
                renotify: readOnly(Boolean(options.renotify)),
                requireInteraction: readOnly(Boolean(options.requireInteraction)),
                data: readOnly(data),
                actions: readOnly(Object.freeze([]))
            });

            // Each on-event property runs its handler as a listener, added when first set and
            // removed when set to null, so listeners added earlier still run first.
            for (const type of notificationEventTypes) {
                let handler = null;
                let listener = null;
                Object.defineProperty(notification, 'on' + type, {
                    __proto__: null,
                    get: () => handler,
                    set: value => {
                        const isObject = value !== null && (typeof value === 'object' || typeof value === 'function');
                        handler = isObject ? value : null;
                        if (handler === null && listener) {
                            notification.removeEventListener(type, listener);
                            listener = null;
                        } else if (handler !== null && !listener) {
                            listener = event => {
                                if (typeof handler === 'function') {
                                    handler.call(notification, event);
                                }
                            };
                            notification.addEventListener(type, listener);
                        }
                    },
                    enumerable: true,
                    configurable: false
                });
            }

            // Without permission nothing is shown: an error event fires instead. The app checks
            // the permission again for every notification it is asked to show.
            if (permissionState !== 'granted') {
                setTimeout(() => {
                    notification.dispatchEvent(new Event('error'));
                }, 0);
                return notification;
            }

            // Generate unique ID for this notification
            const notificationId = generateNotificationId();

            // Handle tag replacement
            if (notification.tag) {
                const existingId = notificationsByTag.get(notification.tag);
                if (existingId && activeNotifications.has(existingId)) {
                    // Close existing notification with same tag
                    activeNotifications.get(existingId).close();
                }
                notificationsByTag.set(notification.tag, notificationId);
            }

            activeNotifications.set(notificationId, notification);

            // Store ID for cleanup
            notification._iTermNotificationId = notificationId;

            // Send notification request to native code
            if (!post) {
                throw new DOMException("Failed to show notification: native bridge not available.", 'AbortError');
            }

            try {
                post({
                    __proto__: null,
                    type: 'show',
                    id: notificationId,
                    title: notification.title,
                    body: notification.body,
                    icon: notification.icon,
                    silent: notification.silent,
                    sessionSecret: sessionSecret
                });
            } catch (error) {
                activeNotifications.delete(notificationId);
                if (notification.tag) {
                    notificationsByTag.delete(notification.tag);
                }
                throw new DOMException("Failed to show notification: " + error.message, 'AbortError');
            }
            if (activeNotifications.size > maximumNumberOfNotifications) {
                forgetOldestNotification();
            }

            // Dispatch show event asynchronously
            setTimeout(() => {
                notification.dispatchEvent(new Event('show'));
            }, 0);

            return notification;
        }

        // Static permission property
        Object.defineProperty(iTermNotification, 'permission', {
            get: function() {
                return permissionState;
            },
            configurable: false,
            enumerable: true
        });

        // Static requestPermission method. The deprecated callback, if given, runs once.
        iTermNotification.requestPermission = function(deprecatedCallback) {
            // Return a Promise
            const promise = new Promise((resolve, reject) => {
                // If permission is already determined, resolve immediately
                if (permissionState !== 'default') {
                    const result = permissionState;
                    resolve(result);
                    return;
                }

                // Check for native bridge availability
                if (!post) {
                    // Keep permission state as 'default' since we can't actually request
                    // This allows pages to retry or handle the case gracefully
                    const result = 'default';
                    permissionState = result;
                    resolve(result);
                    return;
                }

                // Generate request ID
                const currentRequestId = ++requestId;

                // Store the resolve function
                pendingPermissionRequests.set(currentRequestId, {
                    resolve: resolve
                });

                try {
                    // Send permission request to native code
                    post({
                        __proto__: null,
                        type: 'requestPermission',
                        requestId: currentRequestId,
                        sessionSecret: sessionSecret
                    });
                } catch (error) {
                    // Clean up on error
                    pendingPermissionRequests.delete(currentRequestId);
                    const result = 'denied';
                    resolve(result);
                }
            });

            if (typeof deprecatedCallback === 'function') {
                promise.then(permission => {
                    try {
                        deprecatedCallback(permission);
                    } catch (e) {
                        console.error('Error in requestPermission callback:', e);
                    }
                });
            }

            return promise;
        };

        // Method to close notification
        iTermNotification.prototype.close = function() {
            const notificationId = this._iTermNotificationId;
            if (!notificationId || !activeNotifications.has(notificationId)) {
                return;
            }

            // Send close request to native code
            if (post) {
                try {
                    post({
                        __proto__: null,
                        type: 'close',
                        id: notificationId,
                        sessionSecret: sessionSecret
                    });
                } catch (error) {
                    console.warn('Failed to send close message to native:', error);
                }
            }

            // Clean up
            activeNotifications.delete(notificationId);
            if (this.tag) {
                notificationsByTag.delete(this.tag);
            }

            // Dispatch close event
            this.dispatchEvent(new Event('close'));
        };

        // Copy static properties from original Notification (excluding ones we override)
        if (originalNotification) {
            const propsToSkip = new Set(['permission', 'requestPermission', 'prototype', 'name', 'length']);

            for (const prop of Object.getOwnPropertyNames(originalNotification)) {
                if (!propsToSkip.has(prop)) {
                    try {
                        const descriptor = Object.getOwnPropertyDescriptor(originalNotification, prop);
                        if (descriptor && (descriptor.value !== undefined || descriptor.get !== undefined)) {
                            Object.defineProperty(iTermNotification, prop, descriptor);
                        }
                    } catch (e) {
                        // Ignore errors for non-configurable properties or access restrictions
                    }
                }
            }
        }

        // Notification inherits from EventTarget, as the standard says.
        Object.setPrototypeOf(iTermNotification, NativeEventTarget);
        Object.setPrototypeOf(iTermNotification.prototype, NativeEventTarget.prototype);

        // Freeze the constructor to prevent tampering
        Object.freeze(iTermNotification);
        Object.freeze(iTermNotification.prototype);

        // Replace the global Notification and lock it down
        Object.defineProperty(window, 'Notification', {
            value: iTermNotification,
            writable: false,
            configurable: false,
            enumerable: true
        });

        // Creates a handler method that the app calls with the session secret first and at most two
        // more arguments, and that runs `implementation` with them only if the secret is right. The
        // arguments are named, not read from `arguments`, and the implementation is called directly, so
        // neither the secret nor the implementation is ever handed to a built-in method:
        // a built-in slice or apply method, which the page can replace.
        function createSecureHandler(methodName, implementation) {
            return function(providedSecret, first, second) {
                if (providedSecret !== sessionSecret) {
                    console.error('iTermNotificationHandler: Invalid session secret for', methodName);
                    return;
                }
                return implementation(first, second);
            };
        }

        // Handler for native code to call - all methods require valid session secret
        const handlerMethods = {
            // Update permission state
            setPermission: createSecureHandler('setPermission', function(permission) {
                permissionState = validatePermission(permission);
            }),

            // Handle permission request response
            handlePermissionResponse: createSecureHandler('handlePermissionResponse', function(requestId, permission) {
                const validatedPermission = validatePermission(permission);
                permissionState = validatedPermission;
                const pending = pendingPermissionRequests.get(requestId);
                if (pending) {
                    pending.resolve(validatedPermission);
                    pendingPermissionRequests.delete(requestId);
                }
            }),

            // Handle notification click
            handleNotificationClick: createSecureHandler('handleNotificationClick', function(notificationId) {
                const notification = activeNotifications.get(notificationId);
                if (notification) {
                    notification.dispatchEvent(new Event('click'));
                }
            }),

            // Handle notification close
            handleNotificationClose: createSecureHandler('handleNotificationClose', function(notificationId) {
                const notification = activeNotifications.get(notificationId);
                if (notification) {
                    notification.close();
                }
            })
        };

        // Lock down the handler object and its methods
        Object.defineProperty(window, 'iTermNotificationHandler', {
            value: Object.freeze(Object.create(null, {
                setPermission: {
                    value: handlerMethods.setPermission,
                    writable: false,
                    configurable: false,
                    enumerable: true
                },
                handlePermissionResponse: {
                    value: handlerMethods.handlePermissionResponse,
                    writable: false,
                    configurable: false,
                    enumerable: true
                },
                handleNotificationClick: {
                    value: handlerMethods.handleNotificationClick,
                    writable: false,
                    configurable: false,
                    enumerable: true
                },
                handleNotificationClose: {
                    value: handlerMethods.handleNotificationClose,
                    writable: false,
                    configurable: false,
                    enumerable: true
                }
            })),
            writable: false,
            configurable: false,
            enumerable: false
        });
    } catch (err) {
      console.error(
        '[NotificationBridge:init error]',
        'message:', err.message,
        'stack:', err.stack
      );
    }


})();
