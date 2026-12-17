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
      'Después del primer correo con otra dirección de NightMail, los siguientes, empezando por la respuesta, ' +
      'viajan por casilleros que el servidor no puede relacionar con ninguna dirección ni entre sí: deja de ver que la conversación continúa.',
    off: {
      title: 'Desactivados',
      text:
        'Tu correo va al buzón de cada dirección, como siempre. Se siguen leyendo las conversaciones que ya usaban casilleros.',
    },
    on: {
      title: 'Activados',
      text:
        'Solo se usan con quien también los tenga activados. Con los demás, el correo va a su buzón. Lo que envías ' +
        'espera su turno y sale solo: cerca de un minuto por destinatario, y más si hay otros envíos antes.',
    },
    note:
      'Función en pruebas. Solo cambia este perfil en este equipo. El servidor guarda una lista cifrada de tus ' +
      'conversaciones, sin mensajes. Con tus 24 palabras recuperas tus direcciones, esas conversaciones y el correo que siga en el servidor, no el historial. Quien te escribe por casilleros ' +
      'recibe una confirmación cuando su correo llega a uno de tus equipos, pero no sabe si lo has leído.',
    failed: 'No se ha podido cambiar este ajuste. Vuelve a intentarlo.',
    loadFailed: 'No se ha podido leer este ajuste. Vuelve a abrir Ajustes.',
  },
  // «Relleno de escrituras» (Settings.tsx, `get_cover_writes` and `set_cover_writes`):
  // experimental, off by default. The figures are the ones `what_the_cover_costs_in_data` measures (mail::cover).
  coverWrites: {
    legend: 'Relleno de escrituras (experimental)',
    text:
      'Con «Casilleros privados (experimental)» activados, lo que escribes en un casillero no sale al momento: espera ' +
      'su turno, más o menos uno por minuto. Con el relleno, los turnos en los que no tienes nada que escribir envían ' +
      'un casillero falso, que el servidor tira.',
    off: {
      title: 'Desactivado',
      text:
        'Solo sale un casillero cuando hay algo que escribir. Quien vigile tu conexión puede ver cuándo ocurre, con ' +
        'cerca de un minuto de retraso, y cuántos casilleros son. No ve a quién escribes ni qué.',
    },
    on: {
      title: 'Activado',
      text:
        'Sale un casillero por minuto, escribas o no: quien vigile tu conexión no distingue los de verdad. ' +
        'Los correos largos sí se distinguen, por su tamaño, vayan a un buzón o aparte en trozos. ' +
        'Gasta unos 13 MB de subida al día por equipo (medido, y unos 14 MB por Tor), con la app abierta.',
    },
    note:
      'Función en pruebas. Solo cambia este perfil en este equipo y no hace nada sin «Casilleros privados (experimental)». ' +
      'El servidor sí distingue el relleno: frente a él protegen el turno y que los casilleros no llevan remitente. ' +
      'Si el servidor no admite relleno, se deja de enviar hasta que vuelvas a abrir la app.',
    failed: 'No se ha podido cambiar este ajuste. Vuelve a intentarlo.',
    loadFailed: 'No se ha podido leer este ajuste. Vuelve a abrir Ajustes.',
  },
  // «Marcas solo entre tus equipos» and «Borrar del servidor lo que ya tienen tus equipos» (Settings.tsx): experimental, off by default.
  localMarks: {
    legend: 'Marcas solo entre tus equipos (experimental)',
    text:
      'Lo que marcas como leído deja de subir al servidor. Tus equipos se lo cuentan entre sí, junto con lo que borras, ' +
      'destacas o archivas, por los casilleros privados.',
    off: {
      title: 'Desactivado',
      text: 'Las marcas de leído suben al servidor, como siempre.',
    },
    on: {
      title: 'Activado',
      text: 'El servidor deja de saber qué has leído. Necesita «Casilleros privados (experimental)» activados en todos tus equipos.',
    },
    note:
      'Función en pruebas. Solo cambia este perfil en este equipo. Si restauras el perfil con tus 24 palabras, el correo ' +
      'que siga en el servidor aparecerá como no leído. Un equipo sin «Casilleros privados (experimental)» no se entera de las marcas de los demás.',
    failed: 'No se ha podido cambiar este ajuste. Vuelve a intentarlo.',
    loadFailed: 'No se ha podido leer este ajuste. Vuelve a abrir Ajustes.',
  },
  deleteWhenHeld: {
    legend: 'Borrar del servidor lo que ya tienen tus equipos (experimental)',
    text:
      'Cada equipo guarda el correo, comprueba que está bien guardado y avisa a los demás. Cuando lo tienen todos, se ' +
      'borra del servidor. Si falta alguno, se borra a los 7 días de la primera descarga. Con un solo equipo, se borra ' +
      'en cuanto lo ha guardado bien.',
    off: {
      title: 'Desactivado',
      text: 'El correo se queda en el servidor hasta que lo borras o se cumple su plazo.',
    },
    on: {
      title: 'Activado',
      text: 'El correo se borra del servidor según esa regla. Solo funciona con «Casilleros privados (experimental)» activados.',
    },
    note:
      'Función en pruebas: no la actives sin una copia del historial. Un equipo que pase más de 7 días sin abrirse, o sin ' +
      '«Casilleros privados (experimental)», puede quedarse sin el correo que los demás ya han descargado. Las 24 ' +
      'palabras no recuperan el correo que ya se ha borrado del servidor ni el historial: ese viene de otro equipo, de una ' +
      'copia reciente o de un archivo. Si solo usas un equipo y acabas de restaurar el perfil, el correo espera esos 7 días.',
    failed: 'No se ha podido cambiar este ajuste. Vuelve a intentarlo.',
    loadFailed: 'No se ha podido leer este ajuste. Vuelve a abrir Ajustes.',
  },
  // «Tus equipos» and «Copia del historial» (screens/DevicesCard.tsx). The lines that depend on how
  // a copy goes come from screens/devices.ts.
  devices: {
    title: 'Tus equipos',
    text:
      'Los equipos en los que has abierto este perfil con sus 24 palabras. Se avisan entre sí de lo que lees, borras, ' +
      'destacas, archivas y envías, y de qué correo ha guardado cada uno. No se pasan por sí solos el historial que ya ' +
      'tenían: para eso sirve Pasar el historial a un equipo nuevo o una copia.',
    name: 'Nombre de este equipo',
    nameHelp: 'Así lo ven tus otros equipos. Si lo dejas vacío, se usa el de su sistema.',
    save: 'Guardar el nombre del equipo',
    saved: 'Nombre del equipo guardado.',
    nameFailed: 'No se ha podido guardar el nombre. Prueba con uno más corto.',
    needsBoxes:
      'Para ver tus otros equipos, pasarles el historial o dejar una copia en el servidor, activa antes ' +
      '«Casilleros privados (experimental)» en todos ellos.',
    none: 'Todavía no se ha visto ningún otro equipo.',
    unnamed: 'Equipo sin nombre',
    seen: (when: string): string => `Visto por última vez: ${when}`,
    forget: 'Olvidar',
    forgetLabel: (name: string): string => `Olvidar ${name}`,
    forgetTitle: '¿Olvidar este equipo?',
    forgetText:
      'Desaparece de la lista en todos tus equipos. Si alguien vuelve a usarlo, aparecerá otra vez.',
    forgetWarning: 'Esto no echa a un ladrón. Para eso hay que cambiar las claves, que es otra cosa y todavía no se puede hacer desde aquí.',
    cancel: 'Cancelar',
    loadFailed: 'No se ha podido leer el estado de tus equipos. Vuelve a abrir Ajustes.',
    pair: {
      title: 'Pasar el historial a un equipo nuevo',
      text:
        'El equipo nuevo ya debe tener este perfil, restaurado con sus 24 palabras, que no traen el historial. Deja los dos desbloqueados y ' +
        'elige en cada uno cuál es. El historial viaja cifrado por el servidor y se borra de allí al llegar. Si ' +
        'tenías otra copia en el servidor, esta la sustituye.',
      isNew: 'Este es el equipo nuevo',
      isOld: 'Este tiene el correo',
      waitingNew: 'Esperando al otro equipo. Abre allí Ajustes y pulsa Este tiene el correo. Puede tardar un minuto.',
      waitingOld: 'Esperando al otro equipo. Abre allí Ajustes y pulsa Este es el equipo nuevo. Puede tardar un minuto.',
      compare: 'Comprueba que los dos equipos muestran el mismo código.',
      codeLabel: 'Código para comparar',
      same: 'Coinciden',
      different: 'No coinciden',
      differentNote: 'Si no coinciden, alguien más podría tener tus 24 palabras.',
      copyingNew: 'Esperando el historial. Puede tardar mucho si es grande. No bloquees ninguno de los dos equipos.',
      copyingOld: 'Enviando el historial. Puede tardar mucho si es grande. No bloquees ninguno de los dos equipos.',
      waitingArrival: 'El historial ya está en el servidor. Falta que el otro equipo lo reciba.',
      doneNew: 'Este equipo ya tiene el historial.',
      doneOld: 'El otro equipo ya tiene el historial.',
      cancelled: 'El otro equipo ha cancelado. Puedes empezar otra vez en los dos.',
      failed: 'No se ha podido terminar. Empieza otra vez en los dos equipos.',
      cancel: 'Cancelar',
      close: 'Cerrar',
    },
  },
  copies: {
    title: 'Copia del historial',
    text:
      'Las 24 palabras recuperan tus direcciones y el correo que siga en el servidor, no tu historial. Guarda una copia para no perderlo si ' +
      'este equipo se rompe o lo pierdes. Va siempre cifrada y solo se abre con este perfil.',
    never: 'Todavía no has hecho ninguna copia.',
    today: 'Última copia: hoy.',
    daysAgo: (days: number): string => `Última copia: hace ${days === 1 ? '1 día' : `${days} días`}.`,
    remindNever: 'Tienes correo en este equipo y ninguna copia del historial.',
    remindOld: 'Hace más de 30 días que no haces una copia del historial.',
    remindOpen: 'Hacer una copia',
    remindDismiss: 'Cerrar este aviso',
    fileTitle: 'En un archivo',
    fileText: 'Guárdalo fuera de este equipo, por ejemplo en un USB. No caduca.',
    export: 'Guardar en un archivo',
    import: 'Traer de un archivo',
    serverTitle: 'En el servidor',
    serverText:
      'Se borra sola a los 7 días. Sirve para cambiar de equipo, no para guardarla. El servidor no puede leerla, ' +
      'pero ve que la subes o la bajas y su tamaño aproximado.',
    upload: 'Subir una copia',
    check: 'Ver si hay una copia',
    checking: 'Preguntando al servidor…',
    noneThere: 'No hay ninguna copia tuya en el servidor.',
    there: (size: string, until: string): string => `Hay una copia de ${size}. Se borrará el ${until}.`,
    download: 'Traer la copia',
    delete: 'Borrar la copia',
    deleteTitle: '¿Borrar la copia del servidor?',
    deleteText: 'El correo de este equipo se queda como está.',
    unfinished: 'Hay una subida sin terminar.',
    goOn: 'Seguir con la subida',
    discard: 'Descartarla',
    makeFile: 'Guardar una copia en un archivo',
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
      export: 'Guardando la copia…',
      import: 'Añadiendo la copia a este equipo…',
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
      done: 'Copia completa. Lo que estaba pendiente ya está en el servidor. Las 24 palabras no traen el historial: para eso, usa una copia o Pasar el historial.',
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
