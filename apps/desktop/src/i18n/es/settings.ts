// Spanish texts of the `settings` namespace: Settings and the language names.
// This is the shape `en/settings.ts` must repeat.

export default {
  // Name of each language, ALWAYS in its own language (the same in both dictionaries): so whoever does not
  // read the current language can find it. The front screen's selector also uses them, only to read them.
  languageNames: { en: 'English', es: 'Español' },
  // screens/Settings.tsx and screens/settings.ts: the option cards.
  language: {
    legend: 'Idioma',
  },
  layout: {
    legend: 'Disposición',
    three: { title: 'Tres paneles', text: 'La lista y el mensaje, a la vez.' },
    two: { title: 'Dos paneles', text: 'El mensaje se abre en el sitio de la lista. Va mejor en ventanas estrechas.' },
    forced: 'En esta ventana, con este tamaño, no caben tres paneles: se ven dos. Agranda la ventana o baja el tamaño.',
  },
  theme: {
    legend: 'Tema',
    system: { title: 'El del sistema', text: 'Sigue a tu equipo.' },
    light: { title: 'Claro', text: 'Papel cálido.' },
    dark: { title: 'Oscuro', text: 'De noche.' },
    note: 'El correo HTML se ve siempre sobre papel claro, con cualquier tema.',
  },
  size: {
    legend: 'Tamaño de la interfaz',
    /** `percent` is the size "Automático" sets now, already written (`formatPercent`): "Automático (150 %)". */
    automatic: (percent: string): string => `Automático (${percent})`,
    automaticText: 'Se ajusta a la pantalla.',
    standard: 'Tamaño normal.',
    /** `percent` is already written (`formatPercent`): "Un 15 % más grande.". */
    larger: (percent: string): string => `Un ${percent} más grande.`,
    note: 'Agranda toda la app. Por ahora el correo HTML se queda a su tamaño, pero el de solo texto sí crece.',
  },
  // Sound on new mail outside the inbox (the on-screen notice always shows).
  sound: {
    legend: 'Sonido al recibir correo',
    on: { title: 'Activado', text: 'Un sonido breve cuando llega correo.' },
    off: { title: 'Desactivado', text: 'Solo el aviso en pantalla.' },
  },
  // Unread count on the taskbar icon (Windows). Off: no number, but the padlock still shows on locking.
  badgeCount: {
    legend: 'Mostrar el número de correos sin leer en el icono de la barra de tareas',
    on: { title: 'Activado', text: 'El icono de NightMail muestra cuántos correos sin leer hay en la bandeja de entrada.' },
    off: { title: 'Desactivado', text: 'El icono no muestra ningún número. Al bloquear NightMail sigue apareciendo el candado.' },
  },
  // The big animated drawings inside the mailbox (dibujos.ts): the empty inbox, the first address and sending.
  // Activated by default on Windows, deactivated on Linux.
  drawings: {
    legend: 'Dibujos animados dentro del correo',
    on: { title: 'Activados', text: 'Se mueven en la bandeja vacía y aparece uno breve al enviar un mensaje.' },
    off: { title: 'Desactivados', text: 'Se ven quietos y no aparece ninguno al enviar.' },
    note: 'Solo afecta a los dibujos grandes de dentro del correo, no a la pantalla de desbloqueo ni a los indicadores de espera.',
  },
  // screens/ProfileNameCard.tsx: renaming the open profile (accounts.ts, `set_account_name`).
  profileName: {
    title: 'Nombre del perfil',
    text: (max: number): string =>
      `Se ve en la lista de perfiles antes de desbloquear y se guarda sin cifrar en este dispositivo. Hasta ${max} caracteres. Si lo dejas vacío, se muestra Perfil y su número.`,
    label: 'Nombre',
    save: 'Guardar el nombre',
    saving: 'Guardando…',
    saved: 'Nombre del perfil guardado.',
    tooLong: (max: number): string => `Usa como máximo ${max} caracteres.`,
    failed: 'No se ha podido guardar el nombre del perfil. Vuelve a intentarlo.',
    loadFailed: 'No se ha podido leer el nombre del perfil. Vuelve a abrir Ajustes.',
  },
  // The "Casilleros privados" card (Settings.tsx, `get_private_boxes` and `set_private_boxes`): experimental, off by
  // default.
  privateBoxes: {
    legend: 'Casilleros privados (experimental)',
    text:
      'Después del primer correo con otra dirección de NightMail, los siguientes viajan por casilleros que el ' +
      'servidor no puede relacionar con ninguna dirección ni entre sí: deja de ver que la conversación continúa.',
    off: {
      title: 'Desactivados',
      text: 'Todo el correo va al buzón de cada dirección, como siempre.',
    },
    on: {
      title: 'Activados',
      text: 'Solo se usan con quien también los tenga activados. Con los demás, el correo va como siempre.',
    },
    note:
      'Función en pruebas. Solo afecta a este perfil y a este equipo: si restauras el perfil en otro, las ' +
      'conversaciones vuelven a empezar por el buzón.',
    failed: 'No se ha podido cambiar este ajuste. Vuelve a intentarlo.',
    loadFailed: 'No se ha podido leer este ajuste. Vuelve a abrir Ajustes.',
  },
  // The "Privacidad" card (Settings.tsx, `get_privacy_mode` and `set_privacy_mode`): the open profile's mode, kept in
  // its encrypted store. «Privado» waits a few minutes, «Máxima privacidad» up to 6 hours.
  privacy: {
    legend: 'Privacidad',
    text:
      'NightMail guarda en el servidor una copia cifrada de tus mensajes enviados y le indica qué correos has leído ' +
      'o borrado. Así puedes restaurar tu perfil en otro equipo. Aquí eliges cuánto espera antes de hacerlo.',
    private: {
      title: 'Privado (recomendado)',
      text: 'Sube tus cambios en pocos minutos, agrupados y nunca en el momento en que actúas.',
    },
    maximum: {
      title: 'Máxima privacidad',
      text:
        'Espera hasta 6 horas, para que sea más difícil relacionar tus direcciones y tus envíos. Lo más reciente ' +
        'tarda más en llegar al servidor.',
    },
    note: 'Solo afecta a este perfil. El cambio se aplica al momento, también a lo que estaba pendiente.',
    failed: 'No se ha podido cambiar el modo de privacidad. Vuelve a intentarlo.',
    loadFailed: 'No se ha podido leer el modo de privacidad. Vuelve a abrir Ajustes.',
    // «Subir todo ahora» (`upload_all`, `upload_status`): each address uploads what it has waiting at its own moment
    // of the next minute. The state line comes from `uploadLine` (screens/settings.ts).
    upload: {
      text:
        'Antes de cambiar de equipo, puedes subir ya todo lo pendiente, sin las esperas de siempre. Tarda alrededor ' +
        'de un minuto.',
      button: 'Subir todo ahora',
      nothing: 'Todo está en el servidor.',
      /** "Faltan por subir 20 mensajes enviados y 35 avisos de leído o borrado, de 8 direcciones." Either count may be 0, never both. */
      waiting: (sent: number, changes: number, addresses: number): string => {
        const parts = [
          sent > 0 ? (sent === 1 ? '1 mensaje enviado' : `${sent} mensajes enviados`) : '',
          changes > 0 ? (changes === 1 ? '1 aviso de leído o borrado' : `${changes} avisos de leído o borrado`) : '',
        ].filter(Boolean);
        const where = addresses === 1 ? '1 dirección' : `${addresses} direcciones`;
        const lead = sent + changes === 1 ? 'Falta por subir' : 'Faltan por subir';
        return `${lead} ${parts.join(' y ')}, de ${where}.`;
      },
      /** While the first address's moment has not come yet. */
      preparing: 'Preparando la subida…',
      progress: (current: number, total: number): string => `Subiendo. Dirección ${current} de ${total}.`,
      done: 'Copia completa. Ya puedes restaurar este perfil en otro equipo con tus 24 palabras.',
      /** After an upload that could not take everything up. */
      partial: (addresses: number): string =>
        `No se ha podido subir todo. ${addresses === 1 ? 'Queda pendiente 1 dirección' : `Quedan pendientes ${addresses} direcciones`}. ` +
        'Comprueba la conexión y vuelve a intentarlo.',
      /** After an upload the server asked to slow down (`Retry-After`): what is left goes up later by itself. */
      wait: 'El servidor está ocupado. NightMail subirá el resto más tarde.',
      failed: 'No se ha podido empezar a subir. Vuelve a intentarlo.',
      loadFailed: 'No se ha podido leer lo que falta por subir. Vuelve a abrir Ajustes.',
    },
  },
  // "Contraseña" card (the dialog belongs to onboarding).
  password: {
    title: 'Contraseña',
    text:
      'Protege tu frase semilla en este dispositivo. Si la olvidas, solo podrás volver a entrar con las 24 palabras. ' +
      'Si cambias la contraseña, una copia de seguridad antigua de este dispositivo se sigue abriendo con la ' +
      'contraseña antigua.',
    changed: 'Contraseña cambiada.',
    changedNext: 'La próxima vez, desbloquea NightMail con la nueva.',
    change: 'Cambiar la contraseña',
  },
  // The "Frase semilla" card: opens screens/SeedReveal.tsx.
  seed: {
    title: 'Frase semilla',
    text: 'Muestra tus 24 palabras después de pedirte la contraseña.',
    show: 'Ver la frase semilla',
  },
  // screens/SecurityCards.tsx: Tor bridges, for the whole app.
  bridges: {
    title: 'Puentes de Tor',
    text:
      'Si Tor no conecta en esta red (un wifi, un país o una empresa que lo bloquean), pega aquí puentes de ' +
      'bridges.torproject.org o de Tor Browser, uno por línea. Con puentes, NightMail se conecta a Tor solo a través ' +
      'de ellos. Valen para todos los perfiles de este equipo.',
    label: 'Líneas de puentes',
    save: 'Guardar puentes',
    saving: 'Guardando…',
    rejected: (lines: string): string =>
      `Estas líneas no son puentes válidos: ${lines}. Corrígelas o quítalas y vuelve a guardar.`,
    missing: (transports: string): string =>
      `Esta versión de NightMail no trae el programa para ${transports}, así que esos puentes no se usan. Los ` +
      'puentes sin transporte (dirección y huella) funcionan siempre.',
    savedNow: 'Puentes guardados. Tor vuelve a conectar a través de ellos.',
    savedNextStart: 'Puentes guardados. Tor ya está conectado: se usarán la próxima vez que abras NightMail.',
    savedUnused: 'Puentes guardados, pero ninguno se puede usar en esta versión.',
    cleared: 'Puentes quitados. Tor se conectará directamente a la red de Tor.',
  },
  // screens/SecurityCards.tsx: keeping the window out of screenshots.
  capture: {
    title: 'Capturas de pantalla',
    text:
      'NightMail impide que su ventana salga en capturas, grabaciones de pantalla y en Recall de Windows, para que tu ' +
      'correo y tus 24 palabras no acaben guardados fuera de la app. Vale para todo este equipo.',
    label: 'Proteger la ventana frente a capturas',
    offWarning:
      'Sin esta protección, otros programas pueden guardar imágenes de tu correo y de tus 24 palabras. Desactívala ' +
      'solo si lo necesitas, por ejemplo para una asistencia remota.',
  },
  version: 'Versión de NightMail',
};
