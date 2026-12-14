// world-hello.js
// Termurion's own script (not from iTerm2). Runs in Termurion's isolated world at document start
// in every frame so the host knows which frames exist and can target them with the engine's frame handle.
(function() {
    'use strict';
    try {
        if (typeof globalThis.__termurionClient === 'function') {
            globalThis.__termurionClient('{"t":"hello"}');
        }
    } catch (e) {}
})();
