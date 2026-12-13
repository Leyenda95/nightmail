// Spanish texts of the `status` namespace: states and pending items.
// This is the shape `en/status.ts` must repeat.
//
// Only the words are here: which stage or code gets which text (and why) is stated by the `src/` modules. The
// names of buttons that appear inside a sentence (`pending.button`, `notices.retryNow`) are the same source as the
// button, so the sentence never names one that is not there.
import type { ProgressText } from '../../progress.ts';
import { PAID_PLAN, TOKEN_NAME_PLURAL, tokenAmount } from '../brand.ts';
import { plural } from '../locale.ts';

/** A bono title inside a sentence: «bono gratis», «bono Night Plus» (the plan keeps its capitals). */
const bonoInSentence = (title: string): string => title.charAt(0).toLowerCase() + title.slice(1);

/** A stage: the headline and, if there is one, the note (a `null` one is not stored: a dictionary holds no `null`).
 *  English must carry a note on the same stages (checked by `test/i18n.test.ts`). */
const stage = (title: string, note: string | null): ProgressText => (note === null ? { stage: title } : { stage: title, note });

const RETRY = 'Reintentar';
const RESUME = 'Reanudar';
const RETRY_NOW = 'Reintentar ahora';

export default {
  // progress.ts
  progress: {
    stages: {
      queued: stage('En cola', 'Hay otra operación de dirección en marcha. Esta empieza cuando termine.'),
      requestingBono: stage('Pidiendo el bono', null),
      waitingIssuer: stage('Esperando a que se emita el bono', null),
      waitingInclusion: stage('Esperando a que el bono entre en la cadena', 'Cuando entre, el bono quedará confirmado.'),
      walletSyncing: stage('Sincronizando la cartera', 'La primera vez puede tardar.'),
      paying: stage(
        'Pagando',
        'El pago se prepara en este dispositivo y puede tardar. Mientras tanto, puedes seguir leyendo tu correo.',
      ),
      proving: stage(
        'Generando la prueba',
        'Se calcula en este dispositivo, con datos recién leídos de Midnight. Es un cálculo pesado: por eso tarda.',
      ),
      relaying: stage('Enviando a Midnight', 'Esperando a que Midnight confirme la operación.'),
      retrying: stage('Reintentando', 'Un servicio no ha podido atender la petición. Se vuelve a probar tras una pausa.'),
      serverUnreachable: stage('No se puede contactar con el servidor de NightMail', 'Se vuelve a probar tras una pausa.'),
      walletStateDiscarded: stage(
        'Recuperando los datos de la cartera',
        'Parte de los datos guardados de la cartera no se ha podido usar. Puede tardar más que otras veces.',
      ),
      addressReady: stage('Dirección lista', null),
      checkingRecipient: stage('Comprobando destinatario', null),
      recovering: stage('Buscando tus bonos en Midnight', 'Tu frase semilla ya está guardada y cifrada en este dispositivo.'),
    },
    bonoReady: stage('Bono confirmado', null),
    /** `walletSyncing` with its percentage, already written (`formatPercent`): «Sincronizando la cartera (42 %)». */
    walletSyncingAt: (percent: string): string => `Sincronizando la cartera (${percent})`,
    /** The note of the wallet sync started on its own when the profile opens (not by a button). */
    backgroundSyncNote:
      'Se sincroniza en segundo plano desde que se abre el perfil, para que la cartera esté lista al pagar. La primera vez puede tardar.',
    unknown: stage('En marcha', null),
  },

  // pending.ts
  pending: {
    // Lowercase: `pendingParts` capitalises the headline.
    stage: { mailbox: 'creando el buzón', alias: 'creando el alias' },
    button: { resume: RESUME, retry: RETRY },
    inProcess: 'en proceso',
    stopped: 'detenido',
    stoppedWith: (reason: string): string => `detenido: ${reason}`,
    stopGeneric: 'no se pudo completar',
    stopReason: {
      needsName: 'falta el nombre',
      attemptsExhausted: 'tras varios intentos sin éxito',
      nameTaken: 'nombre ocupado',
      nameRejected: 'nombre no válido',
      aliasSuffixTaken: 'terminación del alias ocupada',
      relayerRefused: 'rechazado por el servicio de envío',
      callRejected: 'rechazado por Midnight',
      staleState: 'datos de Midnight atrasados',
      registryChanged: 'los datos de Midnight contradicen lo ya visto',
      clock: 'la hora del dispositivo no coincide',
      contractMismatch: 'hace falta una versión nueva de la app',
      contractUntrusted: 'el servicio ha cambiado sin aviso',
      sidecarTooOld: 'hace falta volver a instalar la app',
    },
    stopCall: {
      notABono: 'Midnight no reconoce el bono',
      noSlotsLeft: 'no quedan huecos en el plan',
    },
    mailboxNamed: (name: string): string => `buzón ${name}`,
    actions: {
      resume: (what: string): string => `${RESUME} el ${what}`,
      retry: (what: string): string => `${RETRY} el ${what}`,
      abandon: (what: string): string => `Cancelar la creación del ${what}`,
    },
    // How the button that finishes a slot is named: one, or both if it is unknown whether it is paused. Buttons go
    // without quotes.
    finishOne: (button: string): string => `el botón ${button}`,
    finishEither: `el botón ${RETRY} (o con el botón ${RESUME}, si se detuvo tras varios intentos)`,
    stillPendingSlot: (button: string): string =>
      'No se puede cancelar: su último intento ya ha llegado a Midnight o está a punto de hacerlo. Termínalo con ' +
      `${button}.`,
    stillPendingBono:
      'Aún no se puede cancelar: la petición todavía puede completarse. Se podrá cancelar cuando venza su plazo.',
  },

  // payment.ts
  payment: {
    unreadable: 'No se pudo leer el precio o el saldo.',
    /** `canRequest`: this network has the test token's faucet, so the sentence says where to get more. */
    insufficient: (token: string, price: string, canRequest: boolean): string =>
      `Saldo insuficiente: tienes ${tokenAmount(token)} y el plan cuesta ${tokenAmount(price)}.` +
      (canRequest ? ` Pide ${TOKEN_NAME_PLURAL} en la cartera de pago y vuelve a intentarlo.` : ''),
    offerNone: 'Elige un plan',
    offerFree: `Pasar a ${PAID_PLAN}`,
    bonoTitle: (paid: boolean): string => `Bono ${paid ? PAID_PLAN : 'gratis'}`,
    confirmed: 'Confirmado.',
    pending: 'pendiente',
    expired: 'caducado',
    // A plan lasts until the registry's next period; then it is renewed by asking for it again (same bono).
    renewal: {
      title: (paid: boolean): string => `Tu plan ${paid ? PAID_PLAN : 'gratis'} ha caducado.`,
      note: 'Tus direcciones siguen siendo tuyas y sigues recibiendo correo. Lo que cambia es el envío: mientras no renueves el plan, el servidor puede limitar o rechazar los correos que mandes.',
      howFree: 'Renovarlo es gratis: pulsa «Renovar el plan gratis».',
      howPaid: `Para renovarlo, vuelve a pagar ${PAID_PLAN} aquí abajo.`,
      open: 'Renovar',
      offer: (paid: boolean): string => `Renovar el plan ${paid ? PAID_PLAN : 'gratis'}`,
      free: 'Renovar el plan gratis',
    },
    cancel: 'Cancelar',
    cancelPaid: {
      label: (title: string): string => `Cancelar el pago pendiente del ${bonoInSentence(title)}`,
      title: '¿Cancelar este pago pendiente?',
      note: 'Si ya se pagó y aún puede completarse, no se podrá cancelar.',
      yes: 'Sí, cancelar el pago',
    },
    cancelFree: {
      label: (title: string): string => `Cancelar la petición pendiente del ${bonoInSentence(title)}`,
      title: '¿Cancelar esta petición pendiente?',
      note: 'Si la petición ya se aceptó y aún puede completarse, no se podrá cancelar.',
      yes: 'Sí, cancelar la petición',
    },
  },

  // addresses.ts
  addresses: {
    noPlan: 'Aún no tienes plan: elige uno para poder crear direcciones.',
    // `paid`: the paid plan, named by its brand (with its capitals), or the free one.
    quotaFull: (paid: boolean, mailboxes: number, aliases: number): string =>
      `No te quedan huecos libres en tu plan ${paid ? PAID_PLAN : 'gratis'} (${mailboxes} ` +
      `${plural(mailboxes, { one: 'buzón', other: 'buzones' }, 'es')} y ${aliases} alias).`,
    // "Direcciones" in the feminine: "1 detenida".
    stoppedTag: (n: number): string => plural(n, { one: '1 detenida', other: `${n} detenidas` }, 'es'),
    inProcessTag: (n: number): string => `${n} en proceso`,
    abandon: {
      title: '¿Abandonar esta dirección?',
      body: [
        'Esta operación no se puede deshacer.',
        'El hueco de tu plan no se libera y nadie podrá volver a registrar esta dirección, tampoco tú.',
      ],
      yes: 'Abandonar dirección',
      no: 'Cancelar',
    },
    abandonButton: 'Abandonar',
    copyAddress: (address: string): string => `Copiar ${address}`,
    abandonAddress: (address: string): string => `Abandonar ${address}`,
    abandoned: 'Dirección abandonada.',
    abandonNote: 'Al abandonar una dirección, el hueco de tu plan no se libera.',
    // "buzón" and "alias" are masculine.
    abandonedCount: (n: number): string => plural(n, { one: '(1 abandonado)', other: `(${n} abandonados)` }, 'es'),
  },

  // notices.ts
  notices: {
    title: 'No se ha podido terminar lo pendiente.',
    busy: 'Reintentando.',
    retryNow: RETRY_NOW,
    serverDown: `El servidor de NightMail no responde. Cuando vuelva a responder, pulsa el botón ${RETRY_NOW} para terminar.`,
    serverBack: `El servidor de NightMail ya responde. Pulsa el botón ${RETRY_NOW}.`,
    failedLabel: (kind: 'mailbox' | 'alias', count: number): string =>
      kind === 'mailbox'
        ? plural(count, { one: 'Un buzón', other: `${count} buzones` }, 'es')
        : plural(count, { one: 'Un alias', other: `${count} alias` }, 'es'),
    unfinished: 'sin terminar.',
    unfinishedWith: (text: string): string => `sin terminar: ${text}`,
    bonosLabel: 'Bonos pendientes',
    unchecked: 'sin comprobar.',
    uncheckedWith: (text: string): string => `sin comprobar: ${text}`,
    // An alarm about the keys of an address (`keyAlarmNotice`). Serious: never softened.
    keyAlarm: {
      title: 'Aviso de seguridad: las claves de una dirección no cuadran.',
      // The registry showed other keys, or dropped an address.
      registry:
        'Los datos del registro de NightMail que ha recibido esta app contradicen lo que ya había visto. En el registro ' +
        'las claves de una dirección son siempre las mismas y ninguna dirección desaparece, así que alguien entre esta app y ' +
        'Midnight puede estar intentando suplantar a alguien o leer su correo.',
      registrySafe:
        'La app no ha usado esos datos: no ha cifrado correo con las claves nuevas ni ha dado por bueno ningún ' +
        'remitente con ellas. Seguirá sola cuando los datos vuelvan a cuadrar con lo que vio la primera vez.',
      changed: 'Han llegado con otras claves:',
      missing: 'Han dejado de aparecer:',
      // The mail server sealed with a key that is not the mailbox's.
      serverSeal:
        'El servidor de correo ha guardado en tu buzón correo cifrado con una clave que no es la de ese buzón, así ' +
        'que no se puede abrir. Puede ser correo estropeado, o que el servidor tenga apuntada otra clave para tu ' +
        'dirección y otra persona pueda leer lo que te llega de fuera de NightMail.',
      serverSealOf: 'Buzones con correo cifrado con otra clave:',
      // The mail server keeps answering "not yours" to the mailbox's own signature.
      serverAuth:
        'El servidor de correo lleva más de media hora rechazando la firma de un buzón tuyo. Si la dirección ya ' +
        'estaba creada y la hora de este equipo es correcta, el servidor tiene apuntada otra clave para esa ' +
        'dirección (o ninguna), y quien tenga esa clave puede estar leyendo su correo.',
      serverAuthOf: 'Buzones que el servidor rechaza:',
      own: 'tuya',
      others: (count: number): string =>
        plural(count, { one: 'Otra dirección del registro', other: `Otras ${count} direcciones del registro` }, 'es'),
      next: 'Si se repite, no escribas nada delicado a esas direcciones y avisa a quien lleve el servicio.',
      dismiss: 'Cerrar el aviso',
    },
    // An address shown as created that Midnight never confirmed (`lostNotice`).
    lost: {
      title: (count: number): string =>
        plural(
          count,
          { one: 'Una dirección no ha llegado a crearse.', other: `${count} direcciones no han llegado a crearse.` },
          'es',
        ),
      // For all of them, by the total.
      cause: (count: number): string =>
        plural(
          count,
          {
            one: 'Midnight no llegó a confirmarla y se ha quitado de tus direcciones.',
            other: 'Midnight no llegó a confirmarlas y se han quitado de tus direcciones.',
          },
          'es',
        ),
      // Under the addresses the app creates again on its own.
      retrying: (count: number): string =>
        plural(
          count,
          {
            one:
              'NightMail vuelve a intentarlo por su cuenta y la verás en «En proceso». No la compartas hasta que vuelva a ' +
              'aparecer.',
            other:
              'NightMail vuelve a intentarlo por su cuenta y las verás en «En proceso». No las compartas hasta que ' +
              'vuelvan a aparecer.',
          },
          'es',
        ),
      // Under those whose slot was spent by someone else: they cannot be created with it.
      spent: (count: number): string =>
        plural(
          count,
          {
            one: 'Su hueco en tu plan ya no sirve. Si te quedan huecos, crea otra dirección.',
            other: 'Sus huecos en tu plan ya no sirven. Si te quedan huecos, crea otras direcciones.',
          },
          'es',
        ),
      dismiss: 'Cerrar el aviso',
    },
  },

  // health.ts
  health: {
    noNetwork:
      'No hay conexión con la red de Midnight (el indexer no responde). Hasta que vuelva no se puede sincronizar la ' +
      'cartera, pagar ni crear direcciones. Si usas una red local, arráncala. Si no, espera unos minutos y vuelve a ' +
      'intentarlo.',
    noProofServer:
      `El proof server de este equipo no responde. Hace falta para crear direcciones, pagar y pedir ${TOKEN_NAME_PLURAL}.` +
      'Arráncalo y vuelve a intentarlo.',
    waiting:
      'Midnight no responde ahora mismo (el indexer no contesta). La operación sigue esperando. Si usas una red local, ' +
      'arráncala.',
  },

  // A server under heavy use asks for proof of work, and solving it is taking more than 2 s (Main's notice strip).
  pow: {
    solving:
      'El servidor está muy ocupado y pide un cálculo antes de atender. Tu ordenador lo está haciendo, puede tardar un ' +
      'poco. No hace falta que hagas nada.',
  },

  // tor.ts: what the person sees about Tor. Tor is always on: there is no setting, only the choice for one profile,
  // and only until Tor connects, of going without it.
  tor: {
    title: 'Tor',
    /** `percent` already written (`formatPercent`). */
    connecting: (percent: string): string => `Conectando a Tor… (${percent})`,
    /** For the screen reader, once: without the percentage, which changes often. */
    connectingAnnounce: 'Conectando a Tor…',
    slowTitle: 'Tor está tardando en conectar.',
    slowText: 'NightMail sigue intentándolo. Mientras tanto, este perfil no se conecta a ningún servidor, para no hacerlo sin Tor.',
    failedTitle: 'No se puede conectar a Tor.',
    failedText:
      'NightMail vuelve a intentarlo por su cuenta. Mientras tanto, este perfil no se conecta a ningún servidor, para no ' +
      'hacerlo sin Tor.',
    // Tor could not start at all (it will not try again until the app opens again): the button is the only way out, or
    // closing and opening NightMail again.
    unavailableTitle: 'No se puede iniciar Tor.',
    unavailableText:
      'Cierra y vuelve a abrir NightMail para intentarlo de nuevo. Mientras tanto, este perfil no se conecta a ningún ' +
      'servidor, para no hacerlo sin Tor.',
    // The app is closing: no button.
    stoppedTitle: 'Tor no está en marcha.',
    stoppedText: 'Este perfil no se conecta a ningún servidor, para no hacerlo sin Tor.',
    // The local test network: its servers are on this computer and never need Tor. No button there.
    localText: 'En la red local de pruebas, los servidores están en este equipo y no necesitan Tor.',
    withoutTorTitle: 'Este perfil está conectado sin Tor esta vez.',
    withoutTorText:
      'El servidor ve desde dónde te conectas y que todas las direcciones de este perfil son de la misma persona. ' +
      'Cuando Tor conecte, este perfil volverá a usarlo por su cuenta.',
    // Tor could not start: it only tries again the next time the app opens.
    withoutTorUntilReopenText:
      'El servidor ve desde dónde se conecta este perfil y que todas sus direcciones son de la misma persona. La ' +
      'próxima vez que se abra NightMail, volverá a intentar conectar con Tor.',
    backOnTor: 'Tor ya está conectado. Este perfil vuelve a usarlo.',
    dismiss: 'Cerrar el aviso',
    button: 'Conectar sin Tor esta vez',
    // Tor failed and waits before its next attempt: this starts it now. Not when Tor could not start.
    retryButton: 'Reintentar ahora',
    confirm: {
      title: '¿Conectar sin Tor esta vez?',
      // What it costs for good comes first. The system asks once more outside the window
      // (`native_confirm.rs`), every time.
      body: [
        'Sin Tor, el servidor de NightMail verá que todas las direcciones de este perfil se conectan desde el mismo ' +
          'sitio: sabrá que son de la misma persona y desde dónde te conectas. Esto no se puede deshacer.',
        'Si Tor no conecta en esta red, prueba antes con los puentes de Tor (Ajustes).',
        'Solo afecta a este perfil y solo hasta que Tor conecte. Entonces volverá a usar Tor por su cuenta, aunque lo ' +
          'que esté en marcha en ese momento puede terminar sin Tor.',
      ],
      // Tor could not start: it only tries again the next time NightMail opens.
      bodyUntilReopen: [
        'Sin Tor, el servidor de NightMail verá que todas las direcciones de este perfil se conectan desde el mismo ' +
          'sitio: sabrá que son de la misma persona y desde dónde te conectas. Esto no se puede deshacer.',
        'Solo afecta a este perfil y hasta que se cierre NightMail. La próxima vez que se abra, volverá a intentar ' +
          'conectar con Tor.',
      ],
      yes: 'Conectar sin Tor',
      no: 'Cancelar',
    },
    // The status panel: the Tor connection as it is, and how the open profile goes out.
    rows: { connection: 'Conexión a Tor', profile: 'Este perfil' },
    words: {
      connected: 'conectado',
      // Tor is connected but nothing through it has got anywhere for a while: Wi-Fi off, airplane mode…
      noInternet: 'sin internet',
      connecting: (percent: string): string => `conectando (${percent})`,
      failed: 'no conecta',
      // Connecting past `TOR_SLOW_MS`: the row beside it still says «conectando» with its percentage.
      slow: 'tarda demasiado',
      unavailable: 'no puede iniciarse',
      stopped: 'detenido',
      throughTor: 'por Tor',
      withoutTor: 'sin Tor esta vez',
      // The local test network: its servers are on this computer, so its traffic never goes through Tor.
      local: 'red local, sin Tor',
      // Tor is not ready and the profile did not choose to go without it: nothing goes out.
      held: 'en espera',
      // Tor cannot start and the profile did not choose to go without it: nothing goes out, and nothing to wait for.
      disconnected: 'sin conexión',
    },
  },
};
