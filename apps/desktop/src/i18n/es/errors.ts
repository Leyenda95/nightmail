// Spanish texts of the `errors` namespace.
// This is the shape `en/errors.ts` must repeat.
//
// The logic (which code says what, which "safe" sentence goes with which path) lives in `src/errors.ts`; only the
// words are here. "What is still safe" is not a template: each code claims only what the core guarantees on every path
// by which that code arrives (`src-tauri/src/**`), and when nothing true can reassure, it is `null`. English must have
// `null` in the same places and claim no more and no less. Written literally: no light metaphors, no exclamation
// marks, informal "tu" and short sentences.
import type { ErrorText } from '../../errors.ts';
import { PAID_PLAN, TOKEN_NAME_PLURAL } from '../brand.ts';
import { REFRESH } from './screensPlan.ts';

/** An error in three parts; a `null` part is not stored (a dictionary holds no `null`). `tsc` does not check that English omits
 *  the same ones (the parts are optional): the tests do at run time
 *  (`test/i18n.test.ts` compares the keys and `test/pure.test.ts` the parts of each error). */
const parts = (what: string, safe: string | null, action: string | null): ErrorText => ({
  what,
  ...(safe === null ? {} : { safe }),
  ...(action === null ? {} : { action }),
});

/** The payment is rejected before it is built, and the sidecar only builds one if no other for the same bono can land. */
const NOT_PAID = 'No se ha pagado nada.';

const RETRY = 'Vuelve a intentarlo.';
const RETRY_SOON = 'Vuelve a intentarlo en un momento.';
const OTHER_NAME = 'Elige otro nombre.';

/** What is not known: nothing is claimed to still be safe. */
const GENERIC = parts('Ha ocurrido un error inesperado.', null, RETRY);

/** `storage` (application layer) and `store` (orchestrator): they can arrive midway through an operation, also after a payment. */
const STORAGE = parts(
  'No se han podido leer o guardar los datos de la app en este dispositivo.',
  null,
  'Cierra la app y ábrela de nuevo.',
);

export default {
  generic: GENERIC,
  retry: RETRY,
  retrySoon: RETRY_SOON,
  otherName: OTHER_NAME,

  copyTooLarge: {
    what: 'La copia supera el tamaño máximo del servidor.',
    action: 'Súbela sin archivos adjuntos o guárdala en un archivo.',
  },
  // One message per code without data; `errors.ts` forces them all to be covered.
  simple: {
    // --- Seed phrase and session
    noSeed: parts(
      'Todavía no hay una frase semilla en este dispositivo.',
      null,
      'Crea un perfil o restaura el tuyo.',
    ),
    seedExists: parts('Ya hay una frase semilla en este dispositivo.', null, 'Desbloquea con tu contraseña.'),
    wrongPassword: parts('Contraseña incorrecta.', null, RETRY),
    invalidPhrase: parts(
      'La frase semilla no es válida.',
      null,
      'Revisa que estén las 24 palabras, en su orden y sin erratas.',
    ),
    emptyPassword: parts('La contraseña no puede estar vacía.', null, 'Escribe una contraseña.'),
    // The user said "No" in the system's own question (outside the window): nothing was done.
    declined: parts('No se ha hecho nada.', null, null),
    // «Máxima privacidad» never connects without Tor.
    // Another device of the profile signed this one out: the profile is being removed from here.
    signedOut: parts('Tu sesión se ha cerrado desde otro dispositivo.', null, null),
    neverWithoutTor: parts(
      'En «Máxima privacidad», NightMail nunca se conecta sin Tor.',
      null,
      'Si Tor no conecta en esta red, añade puentes de Tor en Ajustes.',
    ),
    // On Unix it is rejected with nothing fixed. On Windows the app tries to close them itself and only gets here if it
    // cannot (see `fsutil.rs`).
    insecureFiles: parts(
      'Los ficheros de NightMail en este dispositivo no son privados, así que la app no los abre.',
      null,
      'Haz que solo tu usuario pueda leerlos y cambiarlos, y vuelve a abrir la app.',
    ),
    outOfMemory: parts(
      'A este dispositivo le falta memoria libre para trabajar con la frase semilla.',
      null,
      'Cierra otras aplicaciones y vuelve a intentarlo.',
    ),
    notUnlocked: parts('NightMail está bloqueado.', null, 'Desbloquéalo con tu contraseña.'),
    alreadyUnlocked: parts('NightMail ya está desbloqueado.', null, null),
    badConfig: parts(
      'Faltan ajustes de la app o no son válidos.',
      null,
      'Revisa la configuración y vuelve a abrir la app.',
    ),
    profileInUse: parts(
      'Este perfil ya está abierto en otra ventana de NightMail.',
      null,
      'Usa esa ventana o ciérrala y vuelve a abrir la app.',
    ),
    // Only from opening a profile (`network_or_error` in `lib.rs`): the other profiles are untouched on that path.
    profileUnreadable: parts(
      'No se ha podido leer la red de este perfil.',
      'Los demás perfiles no se ven afectados.',
      'Elige otro perfil.',
    ),
    storage: STORAGE,
    notFound: parts('No se ha encontrado ese mensaje.', null, 'Vuelve a la bandeja.'),
    invalidInput: parts('Ese dato no es válido o es demasiado largo.', null, 'Corrígelo y vuelve a intentarlo.'),
    // Locking is never refused. Only opening another profile (the open one is still unlocked) or deleting a profile
    // with an operation still in flight (the open one, or one finishing it in the background).
    sessionBusy: parts(
      'Ahora no se puede hacer esto porque el perfil sigue abierto o tiene una operación en marcha.',
      null,
      'Inténtalo de nuevo en unos segundos.',
    ),
    profileChanged: parts(
      'Mientras tanto se ha abierto otro perfil.',
      null,
      'Vuelve a intentarlo desde la lista de perfiles.',
    ),
    recoveryPending: parts(
      'La restauración no ha terminado.',
      'Tu frase semilla ya está guardada y cifrada en este dispositivo.',
      'Termina la restauración. Después podrás usar el plan y las direcciones.',
    ),
    noTestToken: parts(`En esta red no se pueden pedir ${TOKEN_NAME_PLURAL} de prueba.`, null, null),
    internal: GENERIC,
    // --- Copies of the history
    copyOffline: parts('Se ha cortado la conexión con el servidor.', null, 'Inténtalo de nuevo cuando vuelva.'),
    copyRefused: parts('El servidor no acepta copias en este momento.', null, 'Inténtalo más tarde o guarda la copia en un archivo.'),
    copyServerFull: parts('El servidor no tiene sitio para más copias.', null, 'Inténtalo más tarde o guarda la copia en un archivo.'),
    copyMissing: parts('Esa copia ya no está en el servidor.', null, 'Sube otra desde el equipo que tiene el correo.'),
    copyOlder: parts('El servidor ha dado una copia más antigua que la última que subiste desde este equipo.', null, 'No se ha restaurado: sube otra copia.'),
    copyNotOne: parts('Ese archivo no es una copia de NightMail.', null, 'Elige otro archivo.'),
    copyNewer: parts('Esa copia se hizo con una versión más nueva de NightMail.', null, 'Actualiza la app y vuelve a intentarlo.'),
    copyOutdated: parts('Esa copia se hizo con una versión anterior de NightMail y ya no se puede abrir.', null, null),
    copyOtherProfile: parts(
      'Esa copia es de otro perfil o se hizo para pasar el historial a otro equipo.',
      null,
      'Elige una copia de este perfil.',
    ),
    copyDamaged: parts('La copia está incompleta o dañada.', null, 'Haz otra copia. El correo que se haya podido leer ya está en este equipo.'),
    copyDisk: parts('No se ha podido leer o escribir el archivo.', null, 'Comprueba que hay espacio libre y que el USB sigue conectado.'),
    copyStorage: STORAGE,
    copyStopped: parts('La copia se ha parado antes de terminar.', null, null),
    // --- Connection to Midnight
    midnightUnavailable: parts('Ahora mismo no hay conexión con Midnight.', null, RETRY_SOON),
    midnightRestarting: parts('Midnight se está reiniciando.', null, 'Vuelve a intentarlo en unos segundos.'),
    midnightTimeout: parts('Midnight no ha respondido a tiempo.', null, RETRY),
    // Fails when starting the connection: true of NOW (the pending notice may carry a payment from another session).
    sidecarTooOld: parts(
      'La parte de NightMail que conecta con Midnight es más antigua que esta app.',
      'Ahora no se ha enviado ni pagado nada.',
      'Vuelve a instalar NightMail.',
    ),
    contractMismatch: parts(
      'Esta versión de NightMail no coincide con el servicio en Midnight.',
      null,
      'Comprueba si hay una versión nueva de NightMail.',
    ),
    // The contract runs something this version was never told about. Not "update and carry on" only:
    // if there is no new version, the change was not announced and the service must not be used. No "nothing was
    // paid": it can also arrive while waiting for a payment already sent.
    contractUntrusted: parts(
      'El servicio de NightMail en Midnight ha cambiado de una forma que esta versión no reconoce.',
      null,
      'NightMail ha dejado de usarlo por tu seguridad. Comprueba si hay una versión nueva de NightMail. Si no la hay, no uses el servicio hasta que NightMail explique el cambio.',
    ),
    // It also appears while waiting for a payment ALREADY sent (the time is checked on each read).
    clock: parts(
      'La hora de este dispositivo no coincide con la de Midnight.',
      null,
      'Pon el dispositivo en hora y vuelve a intentarlo.',
    ),
    // It can arrive while waiting for a bono ALREADY paid.
    staleState: parts(
      'Los datos que llegan de Midnight están atrasados o no cuadran.',
      null,
      'Vuelve a sincronizar y repite la operación.',
    ),
    // The registry read contradicts what this device saw before: never "try again and it will work".
    registryChanged: parts(
      'Los datos que llegan de Midnight contradicen lo que esta app ya había visto: las claves de alguna dirección han cambiado o una dirección ha desaparecido.',
      'Eso no puede pasar en el registro de NightMail, así que la app no usa esos datos: no cifra correo con ellos ni da por bueno ningún remitente.',
      'Mira el aviso de seguridad para ver a qué direcciones afecta. No hay nada que debas aceptar: la app seguirá sola cuando los datos vuelvan a cuadrar.',
    ),
    // --- Plan and bonos
    alreadyHasPlan: parts(
      'Ya tienes el plan gratis. Solo hay uno por frase semilla.',
      null,
      `Si necesitas más direcciones, mira el plan ${PAID_PLAN}.`,
    ),
    busy: parts('Hay otra operación de plan o de cartera en marcha.', null, 'Espera a que termine y vuelve a intentarlo.'),
    // It answered "busy", with an error or halfway: the service may have taken the request as good.
    serviceUnavailable: parts('El servicio no está disponible ahora mismo.', null, 'Vuelve a intentarlo en unos minutos.'),
    // No answer arrived (connection refused or unanswered): most likely the server is not running.
    serverUnreachable: parts('El servidor de NightMail no responde.', null, 'Vuelve a intentarlo en unos minutos.'),
    // The issuer checks the verification and the card BEFORE creating the request: it holds for THIS attempt (an
    // earlier attempt for the same bono may have been accepted, and charged, before issuing failed).
    captchaFailed: parts('No se ha superado la verificación.', 'Con este intento no se ha emitido ningún bono.', RETRY),
    paymentFailed: parts(
      'El pago con tarjeta no se ha aceptado.',
      'Este intento no ha cobrado nada.',
      'Vuelve a intentarlo, o cancela el pago pendiente para pagar de otra forma.',
    ),
    // The server has the paid plan switched off and refuses before anything else (402 payment_unavailable).
    paymentUnavailable: parts(
      'El pago con tarjeta no está disponible ahora mismo.',
      'Este intento no ha cobrado nada.',
      'Vuelve a intentarlo más adelante, o cancela el pago pendiente para pagar de otra forma.',
    ),
    // Here the service DID accept the request: nothing is claimed about what was charged.
    issueFailed: parts('El servicio no ha podido emitir el bono.', null, 'Vuelve a pedirlo.'),
    badReceipt: parts(
      'El servicio ha dado un recibo que no se puede comprobar. No sabemos si tu petición ha quedado registrada.',
      null,
      'Vuelve a intentarlo más tarde.',
    ),
    // It also arrives when YOUR operation had not even started: the bono is claimed by another payment method, and waiting
    // does not fix that (that payment must be repeated or abandoned). Repeating uses the same bono identifier or the same
    // slot: there is no second charge nor second slot.
    stillPending: parts(
      'Hay una operación pendiente que todavía no se ve terminada en Midnight.',
      'Sigue guardada. Repetirla no paga ni gasta dos veces.',
      'Espera unos minutos y vuelve a intentarlo. Si es un pago y quieres hacerlo de otra forma, cancela antes el pago ' +
        'pendiente.',
    ),
    priceChanged: parts('El precio ha cambiado.', NOT_PAID, 'Revisa el precio nuevo y vuelve a pagar.'),
    store: STORAGE,
    // --- Addresses
    nameTaken: parts('Ese nombre ya está en uso.', null, OTHER_NAME),
    // It also appears with no plan at all.
    noFreeSlot: parts(
      'No tienes huecos libres para crear direcciones.',
      null,
      'Para crear más, mira las opciones de «Plan y cartera».',
    ),
    // No "agotado". What happened and what to do: "Reintentar ahora" does not fix it.
    attemptsExhausted: parts(
      'La dirección se ha detenido después de varios intentos.',
      null,
      'Para volver a intentarlo, pulsa Reanudar en «Direcciones».',
    ),
    slotBurned: parts(
      'Ese hueco ya no sirve: se gastó sin llegar a dar una dirección.',
      null,
      'Si te quedan huecos, crea la dirección de nuevo.',
    ),
    needsName: parts(
      'Falta el nombre de un buzón.',
      null,
      'Escribe el nombre tal como lo elegiste y comprobaremos que coincide.',
    ),
    wrongName: parts('Ese nombre no es el de este buzón.', null, 'Escríbelo tal como lo elegiste.'),
    // Deterministic (it comes from fixed keys): repeating gives the same, so nothing is proposed.
    aliasSuffixTaken: parts('No se ha podido crear el alias: su terminación ya la usa otro alias.', null, null),
    // The attempt was already counted on the slot, so it is not released: it stays half-done. The plan payment and the
    // token request show their own texts instead (`relayerRefusedPayment`).
    relayerRefused: parts(
      'El servicio que envía las operaciones a Midnight ha rechazado esta.',
      'La dirección queda sin terminar, guardada en este dispositivo.',
      'Vuelve a intentarlo más tarde desde «En proceso».',
    ),
    // --- Links: the text already says it does not open (fixed by `test/links.test.ts`).
    linkTooLong: parts('Este enlace no se abre porque es demasiado largo.', null, null),
    linkHiddenChars: parts('Este enlace no se abre porque tiene espacios o caracteres ocultos.', null, null),
    linkMalformed: parts('Este enlace no se abre porque no es una dirección web válida.', null, null),
    linkScheme: parts('Este enlace no se abre. Solo se abren direcciones web (https o http).', null, null),
    linkCredentials: parts('Este enlace no se abre porque esconde un usuario o una contraseña.', null, null),
    linkLocal: parts(
      'Este enlace apunta a tu propio equipo o a una red privada y no se puede abrir desde aquí.',
      null,
      null,
    ),
    browserFailed: parts('No se ha podido abrir el navegador.', null, null),
    // --- Sending mail (`send_mail`): the core answers these only when nothing was stored or sent, but nothing is
    // claimed about it (no comforting sentence). The form also uses them for its own checks before sending.
    senderUnavailable: parts('La dirección elegida en «De» no puede enviar correo ahora mismo.', null, 'Elige otra dirección.'),
    senderOutdated: parts(
      'La dirección elegida en «De» se creó con el cifrado anterior y ya no funciona.',
      'Nadie podría responderte a ella. Tus mensajes guardados siguen ahí.',
      'Elige otra dirección o crea una nueva.',
    ),
    subjectInvalid: parts(
      'El asunto es demasiado largo o tiene caracteres ocultos que no se pueden enviar.',
      null,
      'Acórtalo o, si lo has pegado de otro sitio, escríbelo de nuevo.',
    ),
    bodyInvalid: parts(
      'El mensaje tiene caracteres ocultos que no se pueden enviar.',
      null,
      'Si has pegado el texto de otro sitio, escríbelo de nuevo.',
    ),
    messageTooLarge: parts('El mensaje es demasiado grande para enviarlo.', null, 'Acórtalo y vuelve a intentarlo.'),
    recipientInvalid: parts('Esa dirección no es válida.', null, 'Comprueba que está bien escrita.'),
    recipientForeignDomain: parts(
      'Por ahora solo se puede enviar a direcciones de NightMail.',
      null,
      'Comprueba lo que va después de la arroba (@).',
    ),
    recipientNotFound: parts('No se ha encontrado esa dirección en NightMail.', null, 'Comprueba que está bien escrita.'),
    // Its keys cannot receive mail (or two aliases share its ending): repeating gives the same, so nothing is proposed.
    recipientUnusable: parts('Esa dirección existe, pero ahora mismo no puede recibir correo.', null, null),
    registryUnavailable: parts(
      'No se ha podido comprobar la dirección de destino.',
      null,
      'Vuelve a intentarlo en unos minutos.',
    ),
    registryStale: parts(
      'No se ha podido comprobar la dirección de destino porque los datos de Midnight no están al día.',
      null,
      RETRY_SOON,
    ),
    registryClock: parts(
      'La fecha y la hora de este equipo no coinciden con las de Midnight.',
      null,
      'Corrígelas y vuelve a intentarlo.',
    ),
    serverTimeUnavailable: parts(
      'No se ha podido obtener la hora del servidor de NightMail.',
      null,
      'Vuelve a intentarlo en unos minutos.',
    ),
    // Checked here first: the core only says it again.
    tooManyRecipients: parts('Un correo puede ir a 10 direcciones como mucho.', null, 'Quita alguna dirección o envía otro correo.'),
    recipientRepeated: parts('Esa dirección está dos veces.', null, 'Déjala solo una vez.'),
  },

  // --- Codes with data

  /** A wait in words (`errors.ts` decides whether seconds or minutes). */
  wait: {
    moment: 'un momento',
    seconds: (n: number) => `${n} s`,
    minutes: (n: number) => `${n} min`,
  },

  // Unlocking, viewing the phrase or changing the password after 5 failures in a row: the core sets the wait.
  tooManyAttempts: {
    what: 'Demasiados intentos.',
    action: (wait: string) => `Espera ${wait} y vuelve a probar.`,
  },

  // It almost always appears before choosing a slot, but can also arrive on finishing a mailbox ALREADY reserved.
  // Only for a new password (create, restore, change). Also the notice under its field while it is typed (`weakText`).
  weakPassword: {
    problem: {
      word: 'Una palabra sola es fácil de adivinar.',
      name: 'Un nombre solo es fácil de adivinar.',
      repeats: 'Las repeticiones son fáciles de adivinar.',
      sequence: 'Las secuencias como «abc» o «123» son fáciles de adivinar.',
      keys: 'Las teclas seguidas son fáciles de adivinar.',
      date: 'Las fechas son fáciles de adivinar.',
      common: 'Es una contraseña muy común.',
      similar: 'Se parece a una contraseña muy común.',
      other: 'La contraseña no es lo bastante segura.',
    },
    action: 'Añade una o dos palabras más. Mejor si son poco comunes.',
  },

  // What went wrong asking for the passkey, next to a «Reintentar» button (`PasskeyCode.tsx`).
  passkey: {
    bluetoothOff: parts('El Bluetooth de este equipo está desactivado.', null, 'Actívalo y vuelve a intentarlo.'),
    noBluetooth: parts('Este equipo no tiene un Bluetooth compatible.', null, 'Elige otro método de acceso.'),
    expired: parts('Se ha acabado el tiempo.', null, null),
    noSignal: parts('Este equipo no recibe ninguna señal de Bluetooth.', null, 'Desactívalo, actívalo y vuelve a intentarlo.'),
    refused: parts('No se ha confirmado en tu iPhone, iPad o Android.', null, null),
    noNetwork: parts('No se ha podido conectar con tu dispositivo.', null, 'Comprueba tu conexión a internet.'),
    noTor: parts('Tor todavía no está listo.', null, 'Espera un momento y vuelve a intentarlo.'),
    disconnected: parts('Se ha cortado la conexión con tu dispositivo.', null, null),
    noPrf: parts('Esta passkey no funciona con NightMail.', null, 'Usa otro iPhone, iPad o Android, o la frase semilla.'),
    noPasskey: parts('No hay ninguna passkey de NightMail en tu iPhone, iPad o Android.', null, null),
    otherKind: parts('Esa passkey no es de un perfil de NightMail.', null, 'Elige otra.'),
    cancelled: parts('Se ha cancelado.', null, null),
    busy: parts('Hay otra petición abierta.', null, 'Cierra también la ventana de Windows.'),
    notAKey: parts('Eso no era una llave de seguridad.', null, null),
    unsuitableKey: parts('Esta llave no sirve para NightMail.', null, null),
    keyFull: parts('La llave no tiene hueco libre.', null, null),
    /** Also a reason this version does not know. */
    failed: parts('Algo ha fallado con tu iPhone, iPad o Android.', null, null),
  },
  // The same reasons when it was asked of a security key; the rest are said as above.
  securityKey: {
    refused: parts('No se ha confirmado con la llave.', null, null),
    // Windows may leave its window open.
    expired: parts('Se ha acabado el tiempo.', null, 'Cierra también la ventana de Windows.'),
    noPasskey: parts('La llave no tiene ninguna passkey de NightMail.', null, null),
    failed: parts('Algo ha fallado con la llave.', null, null),
  },

  nameRejected: {
    what: (problem: string) => `Ese nombre ${problem}.`,
    problem: {
      invalid: 'no es válido',
      'alias-form': 'tiene forma de alias',
      reserved: 'está reservado',
    },
    /** A reason this version does not know. */
    unknown: 'no se admite',
  },

  callRejected: {
    what: (problem: string) => `La operación no se puede hacer: ${problem}.`,
    problem: {
      // No "todavía": it does not clear by itself (and each repetition counts an attempt), so waiting is not suggested.
      'not-a-bono': 'Midnight no reconoce tu bono',
      'no-slots-left': 'no quedan huecos en tu plan',
      'slot-already-used': 'ese hueco ya se había usado',
      'address-taken': 'el nombre ya es de otra dirección',
      'wrong-token': 'el token no es el que se pide',
      'wrong-amount': 'el importe no es el precio actual',
      'old-price-expired': 'el precio que aceptaste ya ha caducado',
      other: 'no ha pasado una comprobación',
    },
  },

  // It can arrive with a request already accepted (on asking about it): it is not claimed that it did not go out.
  rateLimited: {
    what: 'Hay demasiadas peticiones ahora mismo.',
    action: (wait: string) => `Vuelve a intentarlo dentro de ${wait}.`,
  },

  insufficientFunds: {
    // The app does not show how to receive the token: from it, it is only added with the test networks' faucet.
    token: parts(
      'No hay saldo suficiente en la cartera de pago.',
      NOT_PAID,
      `Si estás en una red de pruebas, pide ${TOKEN_NAME_PLURAL} desde la cartera y vuelve a intentarlo.`,
    ),
    /** A balance this version does not know: which step lacked it is unknown, so nothing is claimed to still be safe. */
    unknown: parts('A la cartera de pago le falta saldo.', null, 'Revisa la cartera y vuelve a intentarlo.'),
  },

  wallet: {
    what: (problem: string) => `La cartera de pago no está disponible: ${problem}.`,
    problem: {
      'not-open': 'no está abierta',
      'already-open': 'ya está abierta',
      'in-use': 'la está usando otro programa',
      'not-synced': 'aún se está sincronizando',
    },
    unknown: 'motivo desconocido',
    /** What to do if another program holds it: after a restart the wallet lock is released by itself. */
    inUseAction: 'Si hay otra ventana de NightMail abierta, ciérrala. Si no hay ninguna, espera un momento y vuelve a intentarlo. Si se repite, reinicia el equipo.',
    /** Only for the reasons the wallet gives BEFORE building a payment (`errors.ts`). */
    notPaid: 'Este intento no ha pagado nada.',
  },

  // `relayerRefused` after an operation of the payment wallet (`errors.ts`, `refusedPaymentText`): the code's own
  // text is about an address. Nothing is claimed about what was paid or received: after a submit left unanswered, a
  // later refusal says nothing about the first copy (`orchestrator/wallet.rs`, `never_sent`).
  relayerRefusedPayment: {
    // A retry meets the same purchase (same bono identifier) or waits until it can no longer land: never a second one.
    purchase: parts(
      'El servicio que envía las operaciones a Midnight ha rechazado el pago del plan.',
      'Repetirlo no paga dos veces.',
      'Vuelve a intentarlo más tarde.',
    ),
    // In the rare case above the tokens may still arrive: first look, then ask again.
    tokens: parts(
      `El servicio que envía las operaciones a Midnight ha rechazado la petición de ${TOKEN_NAME_PLURAL}.`,
      null,
      `Pulsa ${REFRESH} y, si no han llegado, vuelve a pedirlos más tarde.`,
    ),
  },

  // It only comes from Midnight's health query, which changes nothing.
  midnightError: {
    what: 'Midnight ha devuelto un error.',
    /** With the JSON-RPC code, if it arrives well formed. */
    withCode: (code: number) => `Midnight ha devuelto un error (código ${code}).`,
  },
};
