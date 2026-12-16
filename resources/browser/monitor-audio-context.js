(function() {
    'use strict';
    const secret = "{{SECRET}}";
    // postMessage is bound now, before any page script runs, and called directly, so a page that
    // replaces it later never sees the secret. Each message has no prototype.
    const audioHandler = (window.webkit && window.webkit.messageHandlers &&
                          window.webkit.messageHandlers.iTerm2AudioHandler) || null;
    const post = audioHandler ?
        Function.prototype.bind.call(audioHandler.postMessage, audioHandler) : null;
    function report(event) {
        if (!post) {
            return;
        }
        try {
            post({ __proto__: null, event: event, sessionSecret: secret });
        } catch (error) {
        }
    }

    console.debug('[iTerm2 Audio] monitor-audio-context.js loaded');

    // Grab the originals
    const RealAC = window.AudioContext;
    const RealOAC = window.OfflineAudioContext;
    const RealWAC = window.webkitAudioContext;

    // Build proper wrapper classes that extend the real constructors
    class WrappedAC extends RealAC {
        constructor(...args) {
            console.debug('[iTerm2 Audio] AudioContext created on', window.location.href);
            super(...args);
            report('audioContextCreated');
        }
    }

    class WrappedOAC extends RealOAC {
        constructor(...args) {
            console.debug('[iTerm2 Audio] OfflineAudioContext created on', window.location.href);
            super(...args);
            report('offlineAudioContextCreated');
        }
    }

    // 3. Redefine on window as non-writable, non-configurable
    Object.defineProperty(window, 'AudioContext', {
        value: WrappedAC,
        writable: false,
        configurable: false,
        enumerable: true
    });
    Object.defineProperty(window, 'OfflineAudioContext', {
        value: WrappedOAC,
        writable: false,
        configurable: false,
        enumerable: true
    });

    // 4. Also lock down the WebKit alias if present
    if (RealWAC) {
        Object.defineProperty(window, 'webkitAudioContext', {
            value: WrappedAC,
            writable: false,
            configurable: false,
            enumerable: true
        });
    }

    // 5. Freeze the prototypes so methods can't be altered
    Object.freeze(RealAC.prototype);
    Object.freeze(RealOAC.prototype);

    // 6. (Optional) Prevent any future additions to these constructors
    Object.freeze(WrappedAC);
    Object.freeze(WrappedOAC);
})();

