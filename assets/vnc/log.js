// Vor noVNC geladen: merkt sich dessen letzte Fehlermeldung. Das Ereignis "disconnect" nennt
// keinen Grund, er steht nur in der Konsole ("Unsupported security types ...").
const original = console.error.bind(console);
let last = '';
console.error = (...args) => {
    last = String(args[0]).slice(0, 300);
    original(...args);
};
export const lastError = () => last;
