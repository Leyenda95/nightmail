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
      `Se ve en la lista de perfiles antes de desbloquear y se guarda sin cifrar en este dispositivo. Hasta ${max} caracteres.`,
    label: 'Nombre',
    save: 'Guardar el nombre',
    saving: 'Guardando…',
    saved: 'Nombre del perfil guardado.',
    empty: 'Escribe un nombre.',
    tooLong: (max: number): string => `Usa como máximo ${max} caracteres.`,
    failed: 'No se ha podido guardar el nombre del perfil. Vuelve a intentarlo.',
    loadFailed: 'No se ha podido leer el nombre del perfil. Vuelve a abrir Ajustes.',
  },
  // «Relleno de escrituras» (Settings.tsx, `get_cover_writes` and `set_cover_writes`):
  // experimental, off by default. The figures are the ones `what_the_cover_costs_in_data` measures (mail::cover).
  coverWrites: {
    legend: 'Relleno de escrituras (experimental)',
    text:
      'Lo que escribes en un casillero no sale al momento: espera su turno, más o menos uno cada 20 segundos. Con el relleno, los turnos en los que no tienes nada que escribir envían ' +
      'un casillero falso, que el servidor tira.',
    off: {
      title: 'Desactivado',
      text:
        'Solo sale un casillero cuando hay algo que escribir. Quien vigile tu conexión puede ver cuándo ocurre, con ' +
        'unos 20 segundos de retraso, y cuántos casilleros son. No ve a quién escribes ni qué.',
    },
    on: {
      title: 'Activado',
      text:
        'Sale un casillero cada 20 segundos más o menos, escribas o no: quien vigile tu conexión no distingue los de verdad. ' +
        'Los correos largos sí se distinguen, por su tamaño, vayan a un buzón o aparte en trozos. ' +
        'Gasta unos 37 MB de subida al día por equipo (medido, y unos 41 MB por Tor), con la app abierta.',
    },
    note:
      'Función en pruebas. Solo cambia este perfil en este equipo. ' +
      'El servidor sí distingue el relleno: frente a él protegen el turno y que los casilleros no llevan remitente. ' +
      'Si el servidor no admite relleno, se deja de enviar hasta que vuelvas a abrir la app.',
    failed: 'No se ha podido cambiar este ajuste. Vuelve a intentarlo.',
    loadFailed: 'No se ha podido leer este ajuste. Vuelve a abrir Ajustes.',
  },
  // «Tus equipos» and «Copia del historial» (screens/DevicesCard.tsx). The lines that depend on how
  // a copy goes come from screens/devices.ts.
  devices: {
    title: 'Tus equipos',
    text:
      'Los equipos en los que has abierto este perfil. Se avisan entre sí de lo que lees, borras, ' +
      'destacas, archivas y envías, y de qué correo ha guardado cada uno. No se pasan por sí solos el historial que ya ' +
      'tenían: para eso sirve Pasar el historial a un equipo nuevo o una copia.',
    none: 'Todavía no se ha visto ningún otro equipo.',
    unnamed: 'Equipo sin nombre',
    seen: (when: string): string => `Visto por última vez: ${when}`,
    thisDevice: 'Este equipo',
    signOut: 'Cerrar sesión',
    signOutLabel: (name: string): string => `Cerrar la sesión de ${name}`,
    signOutTitle: (name: string): string => `¿Cerrar la sesión de ${name}?`,
    signOutText: 'Ese equipo borrará el perfil y su correo cuando se conecte, pero si está en otras manos esto no lo protege.',
    signOutOthers: 'Cerrar las demás sesiones',
    signOutOthersTitle: '¿Cerrar todas las demás sesiones?',
    signOutOthersText: 'Esos equipos borrarán el perfil y su correo cuando se conecten, pero si alguno está en otras manos esto no lo protege.',
    signOutBusy: 'Cerrando…',
    signOutOthersYes: 'Cerrar sesiones',
    cancel: 'Cancelar',
    loadFailed: 'No se ha podido leer el estado de tus equipos. Vuelve a abrir Ajustes.',
    pair: {
      title: 'Pasar el historial a un equipo nuevo',
      text:
        'Pulsa el botón en el equipo nuevo, con el perfil ya restaurado. El código aparecerá en el otro, que debe tener el ' +
        'perfil abierto. Sustituye a la copia que tengas en el servidor.',
      isNew: 'Este es el equipo nuevo',
      waitingNew: 'Esperando al otro equipo. Allí aparecerá el código por sí solo, al momento si tiene Ajustes abierto.',
      compare: 'Comprueba que los dos equipos muestran el mismo código.',
      codeLabel: 'Código para comparar',
      same: 'Coinciden',
      different: 'No coinciden',
      differentNote: 'Si no coinciden, alguien más podría tener tus 24 palabras.',
      waitingConfirm: 'Esperando la confirmación en el otro equipo.',
      waitingUpload: 'Esperando el historial. El otro equipo lo está subiendo.',
      fetching: 'Trayendo el historial…',
      uploading: 'Subiendo el historial…',
      uploadedWaiting: 'El historial está en el servidor. Esperando la confirmación en el otro equipo.',
      uploadedArrival: 'El historial está en el servidor. Falta que el otro equipo lo reciba.',
      keepOpen: 'No bloquees ninguno de los dos equipos hasta que termine.',
      doneNew: 'Este equipo ya tiene el historial.',
      doneOld: 'El otro equipo ya tiene el historial.',
      cancelled: 'El otro equipo ha cancelado.',
      failed: 'No se ha podido terminar. Empieza otra vez desde el equipo nuevo.',
      cancel: 'Cancelar',
      close: 'Cerrar',
      // The «X» of how it ended, in the new device's card.
      dismiss: 'Cerrar este aviso',
      // The dialog of the device that has the mail (PairingDialog.tsx), which answers by itself.
      dialogTitle: 'Pasar el historial a otro equipo',
      dialogText: 'Otro equipo con tu perfil quiere recibir tu historial. Pulsa Coinciden solo si lo tienes delante y muestra el mismo código.',
    },
  },
  copies: {
    title: 'Copia del historial',
    text:
      'Ni las 24 palabras ni tu passkey recuperan tu historial: guarda una copia por si pierdes este equipo. Se abre con ' +
      'cualquiera de las dos, así que no la guardes junto a las palabras.',
    never: 'Todavía no has hecho ninguna copia.',
    today: 'Última copia: hoy.',
    daysAgo: (days: number): string => `Última copia: hace ${days === 1 ? '1 día' : `${days} días`}.`,
    remindNever: 'Tienes correo en este equipo y ninguna copia del historial.',
    remindOld: 'Hace más de 30 días que no haces una copia del historial.',
    remindOpen: 'Hacer una copia',
    remindDismiss: 'Cerrar este aviso',
    fileTitle: 'En un archivo',
    fileText: 'Guárdalo fuera de este equipo, por ejemplo en un USB. No caduca.',
    export: 'Crear una copia',
    import: 'Restaurar una copia',
    serverTitle: 'En el servidor',
    serverText:
      'Se borra sola a los 7 días. Sirve para cambiar de equipo, no para guardarla. El servidor no puede leerla, ' +
      'pero ve que la subes o la bajas y su tamaño aproximado.',
    upload: 'Subir una copia',
    asking: 'Preguntando al servidor…',
    serverNone: 'No hay copia en el servidor.',
    serverSince: (when: string): string => `Hay una copia desde el ${when}.`,
    serverUntil: (size: string, until: string): string => `Ocupa ${size}. Se borrará sola el ${until}.`,
    serverFailed: 'No se ha podido preguntar al servidor si hay una copia.',
    download: 'Restaurar esta copia',
    // After restoring with the 24 words (ServerCopyOffer.tsx), if there is a copy on the server.
    offer: (when: string): string => `Hay una copia de tu historial en el servidor, desde el ${when}.`,
    offerBring: 'Restaurarla',
    offerDismiss: 'Ahora no',
    delete: 'Borrar la copia',
    deleteTitle: '¿Borrar la copia del servidor?',
    deleteText: 'El correo de este equipo se queda como está.',
    unfinished: 'Hay una subida sin terminar.',
    goOn: 'Seguir con la subida',
    discard: 'Descartarla',
    makeFile: 'Crear una copia en un archivo',
    makeServer: 'Subir una copia al servidor',
    measuring: 'Calculando el tamaño…',
    whole: (size: string): string => `Con archivos adjuntos (${size})`,
    short: (size: string): string => `Sin archivos adjuntos (${size})`,
    shortNote: 'Sin adjuntos ocupa menos, pero de cada archivo solo se guarda el nombre.',
    choose: 'Qué incluir',
    replaces: 'Sustituirá a la copia que ya tienes en el servidor.',
    tooLarge: (max: string): string => `Con los archivos adjuntos supera el máximo del servidor (${max}). Súbela sin ellos o guárdala en un archivo.`,
    tooLargeBoth: (max: string): string => `Supera el máximo del servidor (${max}) incluso sin archivos adjuntos. Guárdala en un archivo.`,
    cancel: 'Cancelar',
    stop: 'Parar',
    running: {
      export: 'Creando la copia…',
      import: 'Restaurando la copia…',
      upload: 'Preparando la copia…',
      download: 'Trayendo la copia…',
      pairSend: 'Preparando el historial…',
      pairFetch: 'Trayendo el historial…',
    },
    uploading: (percent: string): string => `Subiendo: ${percent}`,
    downloading: (percent: string): string => `Bajando: ${percent}`,
    joining: 'Añadiendo el correo a este equipo…',
    exported: 'Copia guardada. Ponla a salvo fuera de este equipo.',
    uploaded: 'La copia está en el servidor. Se borrará en 7 días.',
    joined: (added: number): string =>
      added === 0 ? 'Este equipo ya tenía todo el correo de la copia.' : added === 1 ? 'Se ha añadido 1 mensaje.' : `Se han añadido ${added} mensajes.`,
    // The date sealed in the copy itself, never the one the server gives.
    joinedMade: (when: string): string => `La copia se hizo el ${when}.`,
    noAddress: (count: number): string =>
      `${count === 1 ? 'Ha quedado fuera 1 mensaje' : `Han quedado fuera ${count} mensajes`} de direcciones que este equipo todavía no tiene. ` +
      'Cuando aparezcan en «Direcciones», vuelve a traer el historial.',
    loadFailed: 'No se ha podido leer el estado de las copias. Vuelve a abrir Ajustes.',
  },
  // The "Privacidad" card (Settings.tsx, `get_privacy_mode` and `set_privacy_mode`): the open profile's mode, kept in
  // its encrypted store. «Privado» waits a few minutes, «Máxima privacidad» up to 6 hours.
  privacy: {
    legend: 'Privacidad',
    text:
      'NightMail sube al servidor una copia cifrada de tus mensajes enviados, para tus otros equipos, y le indica qué ' +
      'correos has borrado. Lo que ya tienen todos tus equipos se borra del servidor. Aquí eliges cuánto espera antes de subirlo.',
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
        'Puedes subir ya todo lo pendiente, sin las esperas de siempre, para que llegue antes a tus otros equipos. Tarda ' +
        'alrededor de un minuto. No sirve para cambiar de equipo: para eso, usa una copia o Pasar el historial.',
      button: 'Subir todo ahora',
      nothing: 'Todo está en el servidor.',
      /** "Faltan por subir 20 mensajes enviados y 35 avisos de borrado, de 8 direcciones." Either count may be 0, never both. */
      waiting: (sent: number, changes: number, addresses: number): string => {
        const parts = [
          sent > 0 ? (sent === 1 ? '1 mensaje enviado' : `${sent} mensajes enviados`) : '',
          changes > 0 ? (changes === 1 ? '1 aviso de borrado' : `${changes} avisos de borrado`) : '',
        ].filter(Boolean);
        const where = addresses === 1 ? '1 dirección' : `${addresses} direcciones`;
        const lead = sent + changes === 1 ? 'Falta por subir' : 'Faltan por subir';
        return `${lead} ${parts.join(' y ')}, de ${where}.`;
      },
      /** While the first address's moment has not come yet. */
      preparing: 'Preparando la subida…',
      progress: (current: number, total: number): string => `Subiendo. Dirección ${current} de ${total}.`,
      done: 'Listo. Lo que estaba pendiente ya está en el servidor. Las 24 palabras no traen el historial: para eso, usa una copia o Pasar el historial.',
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
      'Protege tu frase semilla en este dispositivo. Si la olvidas, solo podrás volver a entrar con las 24 palabras o con tu passkey. ' +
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
    legend: 'Capturas de pantalla',
    text:
      'NightMail puede impedir que su ventana salga en capturas, grabaciones de pantalla y en Recall de Windows, para ' +
      'que tu correo y tus 24 palabras no acaben guardados fuera de la app.',
    off: {
      title: 'Desactivado',
      text:
        'Otros programas pueden guardar imágenes de tu correo y de tus 24 palabras. Úsalo solo si lo necesitas, por ' +
        'ejemplo para una asistencia remota.',
    },
    on: {
      title: 'Activado',
      text: 'La ventana no sale en capturas ni en grabaciones. Es lo recomendado.',
    },
    note: 'Vale para todo este equipo, en todos sus perfiles.',
    failed: 'No se ha podido cambiar este ajuste. Vuelve a intentarlo.',
    loadFailed: 'No se ha podido leer este ajuste. Vuelve a abrir Ajustes.',
  },
  version: 'Versión de NightMail',
};
