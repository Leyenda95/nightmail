// Spanish texts of the `screensMail` namespace: mail screens and components.
// This is the shape `en/screensMail.ts` must repeat.
import { plural } from '../locale.ts';

export default {
  // Names of the screens (sidebar and page titles in Main.tsx).
  screens: {
    addresses: 'Direcciones',
    plan: 'Plan y cartera',
    settings: 'Ajustes',
    addressesIntro: 'Cada dirección es un casillero independiente en el servidor. Solo tú sabes que son tuyas.',
    planIntro: 'Un bono es tu derecho a tener direcciones. Queda registrado en Midnight sin decir de quién es.',
    pickMessage: 'Elige un mensaje para leerlo.',
  },
  // screens/common.tsx
  common: {
    retryDoneApp: 'Listo: la app vuelve a intentarlo.',
    retryDoneRepeat: 'Listo: repite la operación.',
    syncing: 'Sincronizando…',
    syncAgain: 'Volver a sincronizar',
    exitDeferred: 'Hay una operación de la cartera de pago en curso: la app se cerrará sola al terminar.',
    exitDeferredSending: 'Enviando los correos pendientes: la app se cerrará sola al terminar.',
    // screens/ExitDialog.tsx: closing the window while the wallet is busy or with mail not sent yet (`exitAsk.ts`).
    exitAsk: {
      title: '¿Cerrar NightMail?',
      sync: [
        'La cartera se está sincronizando. Si cierras ahora, seguirá donde se quedó la próxima vez que abras NightMail.',
        'Si prefieres esperar, la app se cerrará sola al terminar.',
      ],
      payment: [
        'Hay un pago o un plan en curso. Si cierras ahora, quedará sin terminar. Al volver a abrir NightMail se comprobará si llegó a completarse, y si no, tendrás que repetirlo.',
        'Es más seguro esperar. La app se cerrará sola al terminar.',
      ],
      sending: [
        'Hay correos o avisos a tus otros equipos sin salir: si los envías ahora, salen todos juntos, sin esperar su turno.',
      ],
      stay: 'Seguir esperando',
      close: 'Cerrar',
      closeAnyway: 'Cerrar de todos modos',
      /** The X in the corner of the question with mail not gone out yet: it only hides the question. */
      keepOpen: 'Seguir con la app abierta',
      closeUnsent: 'Cerrar sin enviar',
      sendNow: 'Enviar ahora y cerrar',
    },
    // components/Campo.tsx: the eye button of the password fields.
    showPassword: 'Mostrar contraseña',
    hidePassword: 'Ocultar contraseña',
  },
  // screens/Inbox.tsx
  inbox: {
    listLabel: 'Mensajes',
    syncing: 'Sincronizando…',
    syncNow: 'Sincronizar ahora',
    noSubject: '(sin asunto)',
    selectRow: (subject: string): string => `Seleccionar: ${subject}`,
    threadCount: (n: number): string => plural(n, { one: '1 correo en la conversación', other: `${n} correos en la conversación` }, 'es'),
    selectedSr: 'Seleccionado. ',
    unreadSr: 'Sin leer. ',
    resizeLabel: 'Ancho de la lista',
    resizeTitle: 'Arrastra para cambiar el ancho de la lista o haz doble clic para dejarlo como estaba',
    selectAll: 'Seleccionar todo',
    unarchive: 'Sacar del archivo',
    archive: 'Archivar',
    delete: 'Borrar',
    cancelSelection: 'Cancelar selección',
    emptyCappedTitle: 'No hay mensajes de esta dirección entre los más recientes',
    emptyArchivedTitle: 'No queda nada en la bandeja',
    emptyAddressTitle: 'Aún no ha llegado nada a esta dirección',
    emptyTitle: 'Aún no ha llegado nada',
    emptyCapped: (note: string): string => `${note} Puede haber correo de esta dirección más antiguo.`,
    emptyArchived: 'Lo archivado está en Archivo.',
    emptyText: 'Cuando alguien te escriba, el mensaje aparecerá aquí.',
    restoringTitle: 'Falta terminar la restauración',
    restoringText: 'Cuando termine verás aquí tus direcciones y el correo que llegue a partir de ahora.',
    // Just restored with the 24 words, while the mailboxes are fetched for the first time (`restoring`): only what
    // was still waiting on the server comes, never the earlier history.
    fetchingTitle: 'Buscando correo nuevo…',
    fetchingText: 'Traemos el correo que te espera en el servidor. Tu historial anterior puedes traerlo desde una copia o desde otro equipo, en Ajustes.',
    firstTitle: 'Crea tu primera dirección',
    firstIntro: 'Todavía no tienes ninguna. Son dos pasos:',
    firstStep1: 'Elige un plan. Hay uno gratis, con 1 buzón y 2 alias.',
    firstStep2: 'Crea tu buzón con el nombre que quieras, o un alias al azar.',
    // Read before a step already done (its number is replaced by a check mark).
    stepDone: 'Hecho.',
    choosePlan: 'Elegir un plan',
    createAddress: 'Crear una dirección',
    copyAddress: 'Copiar la dirección',
  },
  // screens/Archive.tsx
  archive: {
    listLabel: 'Mensajes archivados',
  },
  // screens/MailDownNotice.tsx
  mailDown: {
    checking: 'Comprobando…',
    retry: 'Reintentar',
  },
  // screens/DeleteDialog.tsx
  deleteDialog: {
    cancel: 'Cancelar',
  },
  // screens/Attachments.tsx
  attachments: {
    title: (n: number): string => `Adjuntos (${n})`,
    note: 'Esta versión enseña los adjuntos, pero todavía no los guarda.',
  },
  // screens/MessageLinks.tsx
  links: {
    title: (n: number): string => `Enlaces de este mensaje (${n})`,
    more: (n: number): string => `Y ${n} más que no se muestran.`,
    confirmTitle: '¿Abrir este enlace en tu navegador?',
    goesTo: 'Lleva a',
    mismatchStart: 'El texto del enlace dice «',
    mismatchEnd: (host: string): string => `», pero en realidad lleva a «${host}».`,
    notSecure: 'Este enlace no usa conexión cifrada (http).',
    openNote: 'Se abrirá en tu navegador. El sitio web verá tu dirección IP y la hora en que lo abres.',
    cancel: 'Cancelar',
    openInBrowser: 'Abrir en el navegador',
    open: 'Abrir…',
    quoteOpen: '«',
    quoteClose: '»',
    noText: '(sin texto)',
  },
  // screens/Reader.tsx
  reader: {
    noSubject: '(sin asunto)',
    from: 'De',
    to: 'Para',
    /** Of the date, only for the screen reader: the date is shown alone. */
    date: 'Fecha',
    /** Signed date and arrival more than 48 h apart. */
    writtenLongBefore: (written: string, received: string): string =>
      `Este correo se escribió el ${written} y ha llegado el ${received}. Puede ser un correo antiguo que alguien ha ` +
      'retenido o vuelto a enviar: tenlo en cuenta antes de actuar por lo que dice.',
    backToInbox: 'Volver a la bandeja',
    backToArchive: 'Volver al archivo',
    backPrefix: (archived: boolean): string => (archived ? 'Volver al ' : 'Volver a la '),
    unarchive: 'Sacar del archivo',
    archive: 'Archivar',
    delete: 'Borrar',
    viewAsHtml: 'Ver como HTML',
    viewAsText: 'Ver como texto',
    close: 'Cerrar el mensaje',
    devMode: 'Modo desarrollo: la protección de la ventana (CSP) solo está activa en la versión compilada.',
    truncated: 'Mensaje incompleto: solo se muestran las cabeceras o parte del contenido.',
    contentTitle: 'Contenido del mensaje',
    unreadable: 'No se ha podido leer este mensaje.',
    noContent: 'Este mensaje no tiene contenido que mostrar.',
    openMessage: 'Mensaje abierto',
    conversation: (n: number): string => plural(n, { one: 'Conversación · 1 correo', other: `Conversación · ${n} correos` }, 'es'),
    conversationOpen: 'Este correo (abierto abajo)',
    conversationYou: 'Tú',
    conversationShow: (who: string): string => `Mostrar el correo de ${who}`,
    conversationUnread: 'sin leer',
    conversationHide: (who: string): string => `Ocultar el correo de ${who}`,
    conversationLoading: 'Cargando…',
    conversationEmpty: '(sin texto)',
    conversationDelete: (who: string): string => `Borrar el correo de ${who}`,
    conversationDeleteOwn: 'Borrar tu correo',
    deleteConversation: 'Borrar conversación',
    reply: 'Responder',
    replyAll: 'Responder a todos',
    replyExternal: 'Solo se puede responder a direcciones de NightMail.',
    replyUnknown: 'No se puede responder porque no se conoce la dirección del remitente.',
    replyForged: 'No se puede responder porque este correo no es auténtico.',
    /** SMTP mail from outside NightMail: next to the sender, always, with an «i» that explains it. */
    sealPlainShort: 'Remitente externo · Llegó sin cifrar',
    sealPlainInfo: 'Qué significa',
    sealPlain:
      'Este correo viene de un proveedor distinto de NightMail y llegó sin cifrar: no va cifrado de extremo a extremo, aunque desde su llegada se guarda cifrado.',
    /** Mail that is not end to end and that the mail server did not take on its own entrance: anyone can
     *  hand it in with any sender. Next to the sender, always. */
    sealUnchecked:
      'Remitente sin comprobar: llegó sin cifrar de punta a punta y nadie ha comprobado quién lo envía. Cualquiera puede escribir esa dirección como remitente.',
    sealUncheckedShort: 'Remitente sin comprobar',
    /** The app's strip above the sender's HTML. */
    paperLabel: 'Contenido del remitente',
    sealVerified: 'Cifrado de punta a punta · remitente comprobado',
    /** End-to-end mail whose sender is not in the registry, even after looking it up again: it can still be answered. */
    sealUnverifiedTitle: 'No se ha podido comprobar quién envía este correo.',
    sealUnverified: 'Su dirección no aparece en el registro.',
    sealVerifiedShort: 'Cifrado de punta a punta, remitente comprobado',
    sealUnverifiedShort: 'Cifrado de punta a punta, remitente sin comprobar',
    /** The registry did not have the sender yet (an address created a moment ago): it is being looked up again. */
    sealChecking: 'Comprobando remitente…',
    sealCheckingShort: 'Cifrado de punta a punta, comprobando remitente',
    /** Not end-to-end mail, yet it claims to come from our mail domain: NightMail only sends end-to-end mail. */
    sealForged: 'Este correo dice venir de NightMail, pero no es auténtico.',
    sealForgedDetail: 'NightMail siempre envía el correo cifrado de punta a punta y este no lo está. No respondas ni abras sus enlaces.',
    sealForgedShort: 'Dice venir de NightMail, pero no es auténtico',
    /** End-to-end mail with proof that it is not what it says: a title and one line with the reason. */
    sealNotAuthentic: 'Este correo no es auténtico.',
    sealNotAuthenticShort: 'Cifrado de punta a punta, pero no es auténtico',
    sealWrongRecipient:
      'Es un correo real de este remitente, pero iba dirigido a otra persona y alguien te lo ha hecho llegar.',
    sealBadSignature: 'La firma no corresponde a la dirección que aparece como remitente.',
    sealUndecodable: 'Su firma ya no se puede leer, así que no hay forma de saber quién lo envió.',
    sealNotAuthenticUnknown: 'No se puede confirmar que lo envíe la dirección que aparece como remitente.',
  },
  // screens/Compose.tsx: writing a message ("Nuevo mensaje" and "Responder").
  compose: {
    newTitle: 'Nuevo mensaje',
    replyTitle: 'Responder',
    from: 'De',
    to: 'Para',
    subject: 'Asunto',
    body: 'Mensaje',
    toHelp: (domain: string): string =>
      `Escribe solo el nombre: se le pone @${domain}. Para varias (hasta 10), sepáralas con comas.`,
    toHelpPlain: 'Una dirección de NightMail, o varias (hasta 10) separadas con comas.',
    toEmpty: 'Escribe la dirección de destino.',
    /** A problem of "Para" about one of its addresses. */
    aboutAddress: (text: string, address: string): string => `${address}: ${text}`,
    size: (used: string, limit: string): string => `Tamaño: ${used} de ${limit}`,
    send: 'Enviar',
    sending: 'Enviando…',
    /** The recipient is not in the registry yet (an address created a moment ago): it is being looked up again. */
    checkingRecipient: 'Comprobando destinatario…',
    discard: 'Descartar',
    shortcut: 'Ctrl+Intro para enviar',
    noAddress: 'Para enviar correo necesitas una dirección propia.',
    /** Every address of the profile was created with the encryption before this one. */
    noAddressOutdated: 'Tus direcciones se crearon con el cifrado anterior y ya no funcionan. Para enviar correo, crea una dirección nueva.',
    goToAddresses: 'Ir a Direcciones',
    discardTitle: '¿Descartar este mensaje?',
    discardText: 'Lo que has escrito no se guarda.',
    replaceTitle: '¿Descartar el mensaje que estás escribiendo?',
    replaceText: 'Para responder se cierra el mensaje que tienes sin enviar. Lo que has escrito no se guarda.',
    keepWriting: 'Seguir escribiendo',
    discardYes: 'Descartar',
    replaceYes: 'Descartar y responder',
    sent: 'Mensaje enviado.',
    /** Mail waits for its turn: nothing has gone out yet. */
    waitsTurn: 'Para proteger tu privacidad, el correo se enviará en breve.',
    /** The "i" beside `waitsTurn` and its explanation; the minutes come from `sendWait.ts`. */
    waitsTurnInfo: 'Cuándo sale el correo',
    waitsTurnWhen: (minutes: number): string =>
      `No sale en el instante en que pulsas Enviar, sino en un momento al azar, para que nadie pueda saber cuándo lo escribiste. Normalmente sale en menos de ${plural(minutes, { one: '1 minuto', other: `${minutes} minutos` }, 'es')}. Con varios destinatarios, cada uno sale en su turno y puede tardar algo más.`,
    dismiss: 'Cerrar el aviso',
  },
  // screens/Sent.tsx: the "Enviados" folder and its reader.
  sent: {
    title: 'Enviados',
    listLabel: 'Mensajes enviados',
    count: (n: number): string => plural(n, { one: '1 mensaje', other: `${n} mensajes` }, 'es'),
    capped: (n: number): string => `Se ven los ${n} más recientes.`,
    empty: 'Aún no has enviado ningún mensaje.',
    // When the profile was restored with its 24 words: this heading and then `emptyRestored`, instead of `empty`. The
    // sent mail never comes back from the server by itself: only from a copy or from another device.
    emptyRestoredTitle: 'Todavía no hay mensajes enviados.',
    emptyRestored: 'Tu historial anterior puedes traerlo desde una copia o desde otro equipo, en Ajustes.',
    refresh: 'Actualizar la lista',
    toSr: 'Para ',
    noSubject: '(sin asunto)',
    noBody: 'Este mensaje no tiene texto.',
    status: {
      queued: 'En cola',
      sent: 'Enviado',
      failed: 'No enviado',
      // Mail through private boxes: only what the app knows.
      boxed: 'Entregado en el casillero',
      received: 'Recibido',
      undelivered: 'No se ha entregado',
      unconfirmed: 'Sin confirmación',
    },
    /** What those states mean, shown with the message open. With several recipients, it is about the one furthest from
     *  having it. */
    statusNote: {
      boxed:
        'El mensaje está cifrado en el servidor, en un casillero que solo puede abrir su destinatario. ' +
        'Todavía no hay confirmación de que lo haya recibido. Puede tardar varios días en llegar.',
      received: 'El mensaje está guardado en un equipo de su destinatario. Esto no indica si lo ha leído.',
      undelivered:
        'El plazo para recogerlo ha terminado y no ha llegado la confirmación de su destinatario, así que puede que no ' +
        'lo haya recibido. Si la confirmación llega más tarde, este estado cambia. NightMail no lo vuelve a enviar por su ' +
        'cuenta. Si es importante, escríbele de nuevo.',
      unconfirmed: 'El plazo para recogerlo ha terminado y no se puede saber si su destinatario lo recibió.',
    },
    // Why a delivery failed, as the core stores it (`SentFailureView`).
    failure: {
      noRecipient: 'La dirección de destino no existe en NightMail.',
      recipientKey: 'La dirección de destino no puede recibir correo.',
      mailboxFull: 'El buzón de destino está lleno.',
      rateLimited: 'Has enviado muchos mensajes en poco tiempo y el servidor pide esperar.',
      tooLarge: 'El servidor de NightMail no acepta un mensaje tan grande.',
      network: 'El servidor de NightMail no ha respondido.',
      chainUnavailable: 'No se ha podido comprobar ahora la dirección de destino.',
      failed: 'El servidor de NightMail no ha aceptado el mensaje.',
      dailyLimit: 'Límite diario de envíos alcanzado.',
      keyUnavailable:
        'La dirección de destino existe, pero el servidor de NightMail no ha entregado lo necesario para cifrarle el mensaje. ' +
        'Un mensaje nunca sale sin cifrar. Puede que su titular aún no haya abierto NightMail desde que creó la dirección.',
      keyMismatch:
        'El servidor de NightMail ha entregado, para cifrar el mensaje, un dato que no corresponde a la dirección de destino. ' +
        'El mensaje no se ha enviado.',
      cannotStore: 'No se ha podido entregar ahora. NightMail lo ha reintentado varias veces sin éxito.',
    },
    retryLater: 'Puedes volver a intentarlo con el botón Reintentar.',
    retryAtTime: (time: string): string => `Podrás reintentarlo a partir de las ${time}.`,
    retryAtDate: (date: string): string => `Podrás reintentarlo a partir del ${date}.`,
    queuedNote: 'Este mensaje todavía no ha salido. Si lleva un rato así, pulsa Reintentar.',
    /** A mail to several: each of the others gets it at its own moment, within a minute of the first. */
    spreadNote: 'Sale a cada destinatario por separado, en el minuto siguiente al primero, para que no salgan juntos.',
    /** The server does not take it now: it is tried again by itself. */
    serverNote: 'El servidor no puede recibirlo ahora. Saldrá solo en cuanto pueda.',
    /** Everything waits for its turn, one every 20 seconds on average. */
    turnNote: 'Saldrá solo en breve, en un momento al azar para proteger tu privacidad.',
    retry: 'Reintentar',
    retrying: 'Reintentando…',
    retried: 'Mensaje enviado.',
    delete: 'Borrar',
    deleteTitle: '¿Borrar este mensaje enviado?',
    deleteText: 'Se borra de este dispositivo y del servidor, y no se puede recuperar.',
    readerLabel: 'Mensaje enviado',
    from: 'De',
    to: 'Para',
    date: 'Enviado',
    state: 'Estado',
    close: 'Cerrar el mensaje',
    backTo: 'Volver a Enviados',
  },
  // components/Sidebar.tsx
  sidebar: {
    // The rail of icons and the name of its first section, which is also that of the menu beside it.
    sectionsLabel: 'Secciones',
    mail: 'Correo',
    /** Read before the open profile's name. */
    profile: 'Perfil: ',
    newMessage: 'Nuevo mensaje',
    unreadAfter: ' sin leer',
    unreadSr: (n: number): string => `, ${n} sin leer`,
    refreshInbox: 'Actualizar la bandeja de entrada',
    yourAddresses: 'Tus direcciones',
    newAddress: 'Nueva dirección',
    noPlan: 'Sin plan todavía',
    choosePlan: 'Elige uno para crear direcciones.',
    mailboxes: 'Buzones',
    aliases: 'Alias',
    sent: 'Enviados',
    lock: 'Bloquear',
    locking: 'Bloqueando…',
    // Under the profile's name: lock and go to the account list.
  },
  // screens/NewMailNotice.tsx: the new-mail notice outside the inbox. Only how many, never from whom nor the subject.
  // screens/DetourNotice.tsx: the operator sends the mail to the recipients' mailboxes for now.
  detour: 'Por una avería, tus correos salen ahora por el buzón de la dirección.',
  // screens/QueueFailedNotice.tsx: mail that waited for its turn and could not go.
  queueFailed: {
    title: (n: number): string =>
      plural(n, { one: 'Un mensaje que estaba en cola no se ha podido enviar.', other: `${n} mensajes que estaban en cola no se han podido enviar.` }, 'es'),
    next: 'En Enviados verás el motivo y qué puedes hacer.',
    open: 'Ver en Enviados',
    dismiss: 'Cerrar el aviso',
  },
  newMail: {
    count: (n: number): string => plural(n, { one: '1 mensaje nuevo', other: `${n} mensajes nuevos` }, 'es'),
    goToInbox: 'Ir a la bandeja',
    dismiss: 'Cerrar el aviso',
  },
};
