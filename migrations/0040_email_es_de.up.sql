-- 0040_email_es_de: every customer email template in Spanish (informal "tú") and German (formal
-- "Sie"), translated from the French text with the same layout and variables. Staff emails
-- (staff_*) stay in French. To be read by a native speaker before the language is launched
-- (back/docs/i18n/README.md, "To review before launch"); wording is then corrected in
-- Admin › E-mails, never here.
--
-- Never overwrites the owner's work: a translation already saved in the admin is kept. Only the
-- development seed's placeholders ("[seed] …") are replaced. Rows written here carry a fixed
-- created_at/updated_at, so the down migration removes only the ones nobody edited since.

INSERT INTO email_template_translations AS t (email_template_id, locale, subject, body_html, body_text, created_at, updated_at)
SELECT e.id, v.locale, v.subject, v.body_html, '', TIMESTAMPTZ '2026-12-04 00:00:00+00', TIMESTAMPTZ '2026-12-04 00:00:00+00'
FROM (VALUES
('abandoned_cart', 'es', $tpl$¿Te has olvidado algo?$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;color:#1d1a17;">Tu cesta te espera</h1>
<p>Los productos de nuestra granja siguen en tu cesta:</p>
<ul>{% for line in lines %}<li>{{ line.quantity }} × {{ line.name }}</li>{% endfor %}</ul>
{{ button(cart_url, "Volver a mi cesta") }}
<p style="font-size:12px;color:#6b6259;">Solo recibirás este correo una vez.</p>$tpl$),
('abandoned_cart', 'de', $tpl$Haben Sie etwas vergessen?$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;color:#1d1a17;">Ihr Warenkorb wartet auf Sie</h1>
<p>Die Produkte unseres Hofs liegen noch in Ihrem Warenkorb:</p>
<ul>{% for line in lines %}<li>{{ line.quantity }} × {{ line.name }}</li>{% endfor %}</ul>
{{ button(cart_url, "Zum Warenkorb") }}
<p style="font-size:12px;color:#6b6259;">Sie erhalten diese E-Mail nur einmal.</p>$tpl$),
('account_deleted', 'es', $tpl$Tu cuenta de {{ site.name }} ha sido eliminada$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Cuenta eliminada</h1>
<p>Tu cuenta y tus datos personales han sido eliminados. Gracias por viajar con nosotros: las puertas de M'ssici siempre estarán abiertas para ti.</p>
<p>El equipo de {{ site.name }}</p>$tpl$),
('account_deleted', 'de', $tpl$Ihr {{ site.name }}-Konto wurde gelöscht$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Konto gelöscht</h1>
<p>Ihr Konto und Ihre personenbezogenen Daten wurden gelöscht. Danke, dass Sie mit uns gereist sind: In M'ssici sind Sie jederzeit willkommen.</p>
<p>Ihr Team von {{ site.name }}</p>$tpl$),
('account_deletion_scheduled', 'es', $tpl$Eliminación de tu cuenta de {{ site.name }} programada$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Eliminación programada</h1>
<p>Hola {{ first_name }}, tu cuenta se eliminará el <strong>{{ date(scheduled_for) }}</strong>. Tus reservas y facturas se conservan de forma anónima para cumplir nuestras obligaciones legales.</p>
<p>¿Has cambiado de opinión?</p>
{{ button(cancel_url, "Cancelar la eliminación") }}
<p>El equipo de {{ site.name }}</p>$tpl$),
('account_deletion_scheduled', 'de', $tpl$Löschung Ihres {{ site.name }}-Kontos geplant$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Löschung geplant</h1>
<p>Hallo {{ first_name }}, Ihr Konto wird am <strong>{{ date(scheduled_for) }}</strong> gelöscht. Ihre Buchungen und Rechnungen werden aufgrund gesetzlicher Pflichten anonymisiert aufbewahrt.</p>
<p>Haben Sie es sich anders überlegt?</p>
{{ button(cancel_url, "Löschung abbrechen") }}
<p>Ihr Team von {{ site.name }}</p>$tpl$),
('account_export_ready', 'es', $tpl$Tus datos de {{ site.name }} están listos$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Tus datos están listos</h1>
<p>Hola {{ first_name }}, la exportación de tus datos está lista. El enlace es válido durante {{ days }} días.</p>
{{ button(link, "Descargar mis datos") }}
<p>El equipo de {{ site.name }}</p>$tpl$),
('account_export_ready', 'de', $tpl$Ihre {{ site.name }}-Daten sind bereit$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Ihre Daten sind bereit</h1>
<p>Hallo {{ first_name }}, der Export Ihrer Daten ist fertig. Der Link ist {{ days }} Tage gültig.</p>
{{ button(link, "Meine Daten herunterladen") }}
<p>Ihr Team von {{ site.name }}</p>$tpl$),
('account_welcome', 'es', $tpl$Te damos la bienvenida a {{ site.name }}$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">¡Te damos la bienvenida{% if first_name %}, {{ first_name }}{% endif %}!</h1>
<p>Tu cuenta está lista. En ella encontrarás tus viajes, tus entradas, tus datos de contacto y tus favoritos.</p>
{{ button(account_url, "Mi cuenta") }}
<p>El equipo de {{ site.name }}</p>$tpl$),
('account_welcome', 'de', $tpl$Willkommen bei {{ site.name }}$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Willkommen{% if first_name %}, {{ first_name }}{% endif %}!</h1>
<p>Ihr Konto ist eingerichtet. Dort finden Sie Ihre Reisen, Ihre Tickets, Ihre Kontaktdaten und Ihre Merkliste.</p>
{{ button(account_url, "Mein Konto") }}
<p>Ihr Team von {{ site.name }}</p>$tpl$),
('back_in_stock', 'es', $tpl${{ product.name }} vuelve a estar disponible$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;color:#1d1a17;">De nuevo en stock</h1>
<p>{{ product.name }}{% if product.variant %} ({{ product.variant }}){% endif %} vuelve a estar disponible. Las cantidades son limitadas.</p>
{{ button(product.url, "Ver el producto") }}$tpl$),
('back_in_stock', 'de', $tpl${{ product.name }} ist wieder da$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;color:#1d1a17;">Wieder auf Lager</h1>
<p>{{ product.name }}{% if product.variant %} ({{ product.variant }}){% endif %} ist wieder erhältlich. Die Mengen sind begrenzt.</p>
{{ button(product.url, "Zum Produkt") }}$tpl$),
('balance_failed', 'es', $tpl$No se ha podido cobrar el saldo ({{ booking.reference }})$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Un pequeño problema con el pago</h1>
<p>Hola {{ guest.first_name }}, no hemos podido cargar en tu tarjeta el saldo de <strong>{{ money(booking.balance_minor, booking.currency) }}</strong>. Tu reserva sigue siendo válida.</p>
<p>Puedes pagar el saldo en línea con otra tarjeta, o contactarnos para pagar a tu llegada.</p>
{{ button(booking.url, "Pagar el saldo") }}
<p>¿Alguna pregunta? Solo tienes que responder a este correo{% if site.whatsapp %} o escribirnos por WhatsApp al <span dir="ltr">{{ site.whatsapp }}</span>{% endif %}.</p>
<p>¡Hasta muy pronto bajo las estrellas!<br>El equipo de {{ site.name }}</p>$tpl$),
('balance_failed', 'de', $tpl$Die Zahlung des Restbetrags ist fehlgeschlagen ({{ booking.reference }})$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Ein kleines Problem mit der Zahlung</h1>
<p>Hallo {{ guest.first_name }}, wir konnten den Restbetrag von <strong>{{ money(booking.balance_minor, booking.currency) }}</strong> nicht von Ihrer Karte abbuchen. Ihre Buchung bleibt gültig.</p>
<p>Sie können den Restbetrag online mit einer anderen Karte bezahlen oder uns kontaktieren, um bei der Ankunft zu zahlen.</p>
{{ button(booking.url, "Restbetrag bezahlen") }}
<p>Haben Sie Fragen? Antworten Sie einfach auf diese E-Mail{% if site.whatsapp %} oder schreiben Sie uns per WhatsApp unter <span dir="ltr">{{ site.whatsapp }}</span>{% endif %}.</p>
<p>Bis bald unter den Sternen!<br>Ihr Team von {{ site.name }}</p>$tpl$),
('balance_reminder', 'es', $tpl$Saldo de tu estancia {{ booking.reference }}$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Tu estancia se acerca, {{ guest.first_name }}</h1>
<p>Quedan <strong>{{ money(booking.balance_minor, booking.currency) }}</strong> por pagar{% if booking.balance_due_on %} antes del {{ date(booking.balance_due_on) }}{% endif %}. Puedes pagar en línea de forma segura.</p>
{{ button(booking.url, "Pagar el saldo") }}
<p>¿Alguna pregunta? Solo tienes que responder a este correo{% if site.whatsapp %} o escribirnos por WhatsApp al <span dir="ltr">{{ site.whatsapp }}</span>{% endif %}.</p>
<p>¡Hasta muy pronto bajo las estrellas!<br>El equipo de {{ site.name }}</p>$tpl$),
('balance_reminder', 'de', $tpl$Restbetrag Ihres Aufenthalts {{ booking.reference }}$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Ihr Aufenthalt rückt näher, {{ guest.first_name }}</h1>
<p>Es sind noch <strong>{{ money(booking.balance_minor, booking.currency) }}</strong> zu zahlen{% if booking.balance_due_on %}, bis zum {{ date(booking.balance_due_on) }}{% endif %}. Sie können sicher online bezahlen.</p>
{{ button(booking.url, "Restbetrag bezahlen") }}
<p>Haben Sie Fragen? Antworten Sie einfach auf diese E-Mail{% if site.whatsapp %} oder schreiben Sie uns per WhatsApp unter <span dir="ltr">{{ site.whatsapp }}</span>{% endif %}.</p>
<p>Bis bald unter den Sternen!<br>Ihr Team von {{ site.name }}</p>$tpl$),
('booking_cancelled', 'es', $tpl${% if booking.status == 'expired' %}Tu solicitud de reserva {{ booking.reference }} ha caducado{% else %}Cancelación de tu reserva {{ booking.reference }}{% endif %}$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Hola {{ guest.first_name }}:</h1>
{% if booking.status == "expired" %}
<p>Como no recibimos la señal a tiempo, tu solicitud de reserva {{ booking.reference }} ha caducado y las plazas reservadas se han liberado.</p>
<p>¿Sigues queriendo venir? Solo tienes que volver a reservar en nuestra web o contactarnos: haremos lo posible por encontrarte sitio.</p>
{% else %}
<p>Te confirmamos la cancelación de tu reserva {{ booking.reference }}{% if booking.cancelled_at %} el {{ date(booking.cancelled_at) }}{% endif %}.</p>
{% if booking.amount_paid_minor > 0 %}<p>Ya has pagado {{ money(booking.amount_paid_minor, booking.currency) }}. El posible reembolso se calcula según las condiciones de cancelación de tu tarifa: te escribiremos al respecto en un plazo de 7 días.</p>{% endif %}
<p>Esperamos tener el placer de recibirte en otra ocasión.</p>
{% endif %}
{% include "booking_summary.html" %}
<p>Un cordial saludo,<br>El equipo de {{ site.name }}</p>$tpl$),
('booking_cancelled', 'de', $tpl${% if booking.status == 'expired' %}Ihre Buchungsanfrage {{ booking.reference }} ist abgelaufen{% else %}Stornierung Ihrer Buchung {{ booking.reference }}{% endif %}$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Hallo {{ guest.first_name }},</h1>
{% if booking.status == "expired" %}
<p>Da die Anzahlung nicht rechtzeitig eingegangen ist, ist Ihre Buchungsanfrage {{ booking.reference }} abgelaufen und die reservierten Plätze wurden freigegeben.</p>
<p>Möchten Sie trotzdem kommen? Buchen Sie einfach erneut auf unserer Website oder kontaktieren Sie uns: Wir tun unser Bestes, um einen Platz für Sie zu finden.</p>
{% else %}
<p>Wir bestätigen die Stornierung Ihrer Buchung {{ booking.reference }}{% if booking.cancelled_at %} am {{ date(booking.cancelled_at) }}{% endif %}.</p>
{% if booking.amount_paid_minor > 0 %}<p>Sie haben bereits {{ money(booking.amount_paid_minor, booking.currency) }} bezahlt. Eine eventuelle Erstattung richtet sich nach den Stornierungsbedingungen Ihres Tarifs: Wir melden uns dazu innerhalb von 7 Tagen bei Ihnen.</p>{% endif %}
<p>Wir hoffen, Sie ein anderes Mal bei uns begrüßen zu dürfen.</p>
{% endif %}
{% include "booking_summary.html" %}
<p>Mit freundlichen Grüßen<br>Ihr Team von {{ site.name }}</p>$tpl$),
('booking_claim', 'es', $tpl$Añadir la reserva {{ reference }} a una cuenta$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">¿Añadir esta reserva a una cuenta?</h1>
<p>Alguien quiere añadir la reserva <strong>{{ reference }}</strong> a su cuenta de {{ site.name }}. Si eres tú, confírmalo:</p>
{{ button(link, "Añadir a mi cuenta") }}
<p style="font-size:13px;color:#6b6258;">Este enlace es válido durante 24 horas. Si no, ignora este correo: no cambiará nada.</p>
<p>El equipo de {{ site.name }}</p>$tpl$),
('booking_claim', 'de', $tpl$Buchung {{ reference }} zu einem Konto hinzufügen$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Diese Buchung zu einem Konto hinzufügen?</h1>
<p>Jemand möchte die Buchung <strong>{{ reference }}</strong> zu seinem {{ site.name }}-Konto hinzufügen. Wenn Sie das sind, bestätigen Sie bitte:</p>
{{ button(link, "Zu meinem Konto hinzufügen") }}
<p style="font-size:13px;color:#6b6258;">Dieser Link ist 24 Stunden gültig. Andernfalls ignorieren Sie diese E-Mail einfach: Es ändert sich nichts.</p>
<p>Ihr Team von {{ site.name }}</p>$tpl$),
('booking_claimed', 'es', $tpl$La reserva {{ reference }} ya está en tu cuenta$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Reserva añadida</h1>
<p>Hola {{ first_name }}, la reserva <strong>{{ reference }}</strong> ya forma parte de tus viajes.</p>
{{ button(trip_url, "Ver el viaje") }}
<p>El equipo de {{ site.name }}</p>$tpl$),
('booking_claimed', 'de', $tpl$Die Buchung {{ reference }} ist jetzt in Ihrem Konto$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Buchung hinzugefügt</h1>
<p>Hallo {{ first_name }}, die Buchung <strong>{{ reference }}</strong> gehört jetzt zu Ihren Reisen.</p>
{{ button(trip_url, "Reise ansehen") }}
<p>Ihr Team von {{ site.name }}</p>$tpl$),
('booking_confirmation', 'es', $tpl$Tu estancia está confirmada — {{ booking.reference }}$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">¡Confirmado, {{ guest.first_name }}!</h1>
<p>Buenas noticias: tu reserva está confirmada. Tenemos muchas ganas de recibirte en M'ssici{% if booking.arrival_date %} el {{ date(booking.arrival_date) }}{% endif %}.</p>
{% include "booking_summary.html" %}
{% if booking.balance_minor > 0 %}<p>El saldo de <strong>{{ money(booking.balance_minor, booking.currency) }}</strong> se paga {% if booking.balance_due_on %}antes del {{ date(booking.balance_due_on) }}{% else %}a tu llegada{% endif %}.</p>{% endif %}
<p>{% if booking.check_in_from %}La llegada es a partir de las {{ booking.check_in_from }}. {% endif %}Unos días antes de tu llegada te enviaremos el itinerario y nuestros consejos para preparar tu estancia.</p>
{% include "cancellation_policy.html" %}
{{ button(booking.url, "Gestionar mi reserva") }}
<p>¡Hasta muy pronto!<br>El equipo de {{ site.name }}</p>$tpl$),
('booking_confirmation', 'de', $tpl$Ihr Aufenthalt ist bestätigt — {{ booking.reference }}$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Alles bestätigt, {{ guest.first_name }}!</h1>
<p>Gute Nachrichten: Ihre Buchung ist bestätigt. Wir freuen uns darauf, Sie{% if booking.arrival_date %} am {{ date(booking.arrival_date) }}{% endif %} in M'ssici zu begrüßen.</p>
{% include "booking_summary.html" %}
{% if booking.balance_minor > 0 %}<p>Der Restbetrag von <strong>{{ money(booking.balance_minor, booking.currency) }}</strong> ist {% if booking.balance_due_on %}bis zum {{ date(booking.balance_due_on) }}{% else %}bei Ihrer Ankunft{% endif %} zu zahlen.</p>{% endif %}
<p>{% if booking.check_in_from %}Die Anreise ist ab {{ booking.check_in_from }} Uhr möglich. {% endif %}Einige Tage vor Ihrer Ankunft senden wir Ihnen die Wegbeschreibung und unsere Tipps zur Vorbereitung Ihres Aufenthalts.</p>
{% include "cancellation_policy.html" %}
{{ button(booking.url, "Meine Buchung verwalten") }}
<p>Bis bald!<br>Ihr Team von {{ site.name }}</p>$tpl$),
('booking_declined', 'es', $tpl$No hemos podido aceptar tu solicitud {{ booking.reference }}$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Lo sentimos, {{ guest.first_name }}</h1>
<p>Lamentablemente no podemos recibirte en las fechas solicitadas{% if booking.arrival_date %} (a partir del {{ date(booking.arrival_date) }}){% endif %}.</p>
{% if booking.cancellation_reason %}<p style="margin:16px 0;padding:12px 16px;background-color:#fbf7f0;border-radius:6px;">{{ booking.cancellation_reason }}</p>{% endif %}
<p>Si has pagado algún importe, se te reembolsará íntegramente en tu medio de pago original.</p>
<p>Puede que otras fechas sigan libres: estaremos encantados de recibirte en otra ocasión.</p>
{{ button(site.url, "Ver la disponibilidad") }}
<p>¿Alguna pregunta? Solo tienes que responder a este correo{% if site.whatsapp %} o escribirnos por WhatsApp al <span dir="ltr">{{ site.whatsapp }}</span>{% endif %}.</p>
<p>¡Hasta muy pronto bajo las estrellas!<br>El equipo de {{ site.name }}</p>$tpl$),
('booking_declined', 'de', $tpl$Wir konnten Ihre Anfrage {{ booking.reference }} leider nicht annehmen$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Es tut uns leid, {{ guest.first_name }}</h1>
<p>Leider können wir Sie zu den gewünschten Daten{% if booking.arrival_date %} (ab dem {{ date(booking.arrival_date) }}){% endif %} nicht empfangen.</p>
{% if booking.cancellation_reason %}<p style="margin:16px 0;padding:12px 16px;background-color:#fbf7f0;border-radius:6px;">{{ booking.cancellation_reason }}</p>{% endif %}
<p>Falls Sie bereits etwas bezahlt haben, erstatten wir Ihnen den vollen Betrag auf Ihr ursprüngliches Zahlungsmittel.</p>
<p>Vielleicht sind andere Daten noch frei: Wir würden uns freuen, Sie ein anderes Mal zu begrüßen.</p>
{{ button(site.url, "Verfügbarkeit ansehen") }}
<p>Haben Sie Fragen? Antworten Sie einfach auf diese E-Mail{% if site.whatsapp %} oder schreiben Sie uns per WhatsApp unter <span dir="ltr">{{ site.whatsapp }}</span>{% endif %}.</p>
<p>Bis bald unter den Sternen!<br>Ihr Team von {{ site.name }}</p>$tpl$),
('booking_magic_link', 'es', $tpl$Tu enlace de acceso a la reserva {{ booking.reference }}$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Tu reserva {{ booking.reference }}</h1>
<p>Hola {{ guest.first_name }}, aquí tienes tu enlace personal para consultar y gestionar tu reserva. Es válido durante una hora y solo funciona una vez.</p>
{{ button(access_url, "Abrir mi reserva") }}
<p style="font-size:13px;color:#6b6258;">¿No has hecho esta solicitud? Simplemente ignora este correo: nadie puede acceder a tu reserva sin este enlace.</p>
<p>¡Hasta muy pronto bajo las estrellas!<br>El equipo de {{ site.name }}</p>$tpl$),
('booking_magic_link', 'de', $tpl$Ihr Zugangslink zur Buchung {{ booking.reference }}$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Ihre Buchung {{ booking.reference }}</h1>
<p>Hallo {{ guest.first_name }}, hier ist Ihr persönlicher Link, um Ihre Buchung anzusehen und zu verwalten. Er ist eine Stunde gültig und funktioniert nur einmal.</p>
{{ button(access_url, "Meine Buchung öffnen") }}
<p style="font-size:13px;color:#6b6258;">Sie haben das nicht angefordert? Ignorieren Sie diese E-Mail einfach: Ohne diesen Link kann niemand auf Ihre Buchung zugreifen.</p>
<p>Bis bald unter den Sternen!<br>Ihr Team von {{ site.name }}</p>$tpl$),
('booking_modified', 'es', $tpl$Tu reserva {{ booking.reference }} ha sido modificada$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Hola {{ guest.first_name }}:</h1>
<p>Tu reserva se ha modificado correctamente. Aquí tienes el resumen actualizado: revisa las fechas y los servicios, por favor.</p>
{% include "booking_summary.html" %}
{% if booking.balance_minor > 0 %}<p>Pendiente de pago: <strong>{{ money(booking.balance_minor, booking.currency) }}</strong>{% if booking.balance_due_on %} antes del {{ date(booking.balance_due_on) }}{% endif %}.</p>{% endif %}
{% include "cancellation_policy.html" %}
{{ button(booking.url, "Ver mi reserva") }}
<p>Si algo no es correcto, solo tienes que responder a este correo.</p>
<p>¡Hasta pronto!<br>El equipo de {{ site.name }}</p>$tpl$),
('booking_modified', 'de', $tpl$Ihre Buchung {{ booking.reference }} wurde geändert$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Hallo {{ guest.first_name }},</h1>
<p>Ihre Buchung wurde erfolgreich geändert. Hier ist die aktualisierte Übersicht: Bitte prüfen Sie die Daten und Leistungen.</p>
{% include "booking_summary.html" %}
{% if booking.balance_minor > 0 %}<p>Noch zu zahlen: <strong>{{ money(booking.balance_minor, booking.currency) }}</strong>{% if booking.balance_due_on %} bis zum {{ date(booking.balance_due_on) }}{% endif %}.</p>{% endif %}
{% include "cancellation_policy.html" %}
{{ button(booking.url, "Meine Buchung ansehen") }}
<p>Falls etwas nicht stimmt, antworten Sie einfach auf diese E-Mail.</p>
<p>Bis bald!<br>Ihr Team von {{ site.name }}</p>$tpl$),
('booking_payment_link', 'es', $tpl$Buenas noticias: tu solicitud {{ booking.reference }} ha sido aceptada$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">¡Buenas noticias, {{ guest.first_name }}!</h1>
<p>Podemos recibirte. Para confirmar tu estancia, solo falta pagar <strong>{{ money(booking.deposit_remaining_minor, booking.currency) }}</strong>{% if booking.hold_expires_at %} antes del {{ datetime(booking.hold_expires_at) }}{% endif %}. Te guardamos las plazas hasta entonces.</p>
{{ button(booking.url, "Pagar y confirmar") }}
{% include "booking_summary.html" %}
{% include "cancellation_policy.html" %}
<p>¿Alguna pregunta? Solo tienes que responder a este correo{% if site.whatsapp %} o escribirnos por WhatsApp al <span dir="ltr">{{ site.whatsapp }}</span>{% endif %}.</p>
<p>¡Hasta muy pronto bajo las estrellas!<br>El equipo de {{ site.name }}</p>$tpl$),
('booking_payment_link', 'de', $tpl$Gute Nachrichten: Ihre Anfrage {{ booking.reference }} wurde angenommen$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Gute Nachrichten, {{ guest.first_name }}!</h1>
<p>Wir können Sie empfangen. Um Ihren Aufenthalt zu bestätigen, sind noch <strong>{{ money(booking.deposit_remaining_minor, booking.currency) }}</strong> zu zahlen{% if booking.hold_expires_at %}, bis zum {{ datetime(booking.hold_expires_at) }}{% endif %}. Bis dahin halten wir Ihre Plätze frei.</p>
{{ button(booking.url, "Bezahlen und bestätigen") }}
{% include "booking_summary.html" %}
{% include "cancellation_policy.html" %}
<p>Haben Sie Fragen? Antworten Sie einfach auf diese E-Mail{% if site.whatsapp %} oder schreiben Sie uns per WhatsApp unter <span dir="ltr">{{ site.whatsapp }}</span>{% endif %}.</p>
<p>Bis bald unter den Sternen!<br>Ihr Team von {{ site.name }}</p>$tpl$),
('booking_received', 'es', $tpl$Hemos recibido tu solicitud de reserva {{ booking.reference }}$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">¡Gracias, {{ guest.first_name }}!</h1>
<p>Hemos recibido tu solicitud de reserva en el campamento de M'ssici. Todavía no está confirmada: te explicamos los siguientes pasos.</p>
{% if booking.deposit_remaining_minor > 0 %}
<p><strong>Para confirmar tu estancia, paga una señal de {{ money(booking.deposit_remaining_minor, booking.currency) }}</strong>{% if booking.hold_expires_at %} antes del {{ datetime(booking.hold_expires_at) }}{% endif %}. Pasado ese plazo, las plazas que te reservamos se liberarán.</p>
{% if payment_instructions %}<p style="margin:16px 0;padding:12px 16px;background-color:#fbf7f0;border-radius:6px;white-space:pre-line;">{{ payment_instructions }}</p>{% endif %}
{% else %}
<p>Nuestro equipo está comprobando la disponibilidad y te confirmará la estancia muy pronto{% if booking.hold_expires_at %}, como muy tarde el {{ datetime(booking.hold_expires_at) }}{% endif %}.</p>
{% endif %}
{% include "booking_summary.html" %}
{% include "cancellation_policy.html" %}
{{ button(booking.url, "Ver mi reserva") }}
<p>¿Alguna pregunta? Solo tienes que responder a este correo{% if site.whatsapp %} o escribirnos por WhatsApp al <span dir="ltr">{{ site.whatsapp }}</span>{% endif %}.</p>
<p>¡Hasta muy pronto bajo las estrellas!<br>El equipo de {{ site.name }}</p>$tpl$),
('booking_received', 'de', $tpl$Wir haben Ihre Buchungsanfrage {{ booking.reference }} erhalten$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Vielen Dank, {{ guest.first_name }}!</h1>
<p>Wir haben Ihre Buchungsanfrage für das Camp in M'ssici erhalten. Sie ist noch nicht bestätigt: So geht es weiter.</p>
{% if booking.deposit_remaining_minor > 0 %}
<p><strong>Um Ihren Aufenthalt zu bestätigen, zahlen Sie bitte eine Anzahlung von {{ money(booking.deposit_remaining_minor, booking.currency) }}</strong>{% if booking.hold_expires_at %} bis zum {{ datetime(booking.hold_expires_at) }}{% endif %}. Danach werden die für Sie reservierten Plätze freigegeben.</p>
{% if payment_instructions %}<p style="margin:16px 0;padding:12px 16px;background-color:#fbf7f0;border-radius:6px;white-space:pre-line;">{{ payment_instructions }}</p>{% endif %}
{% else %}
<p>Unser Team prüft die Verfügbarkeit und bestätigt Ihren Aufenthalt in Kürze{% if booking.hold_expires_at %}, spätestens am {{ datetime(booking.hold_expires_at) }}{% endif %}.</p>
{% endif %}
{% include "booking_summary.html" %}
{% include "cancellation_policy.html" %}
{{ button(booking.url, "Meine Buchung ansehen") }}
<p>Haben Sie Fragen? Antworten Sie einfach auf diese E-Mail{% if site.whatsapp %} oder schreiben Sie uns per WhatsApp unter <span dir="ltr">{{ site.whatsapp }}</span>{% endif %}.</p>
<p>Bis bald unter den Sternen!<br>Ihr Team von {{ site.name }}</p>$tpl$),
('cart_abandoned', 'es', $tpl$Puede que tus fechas en M'ssici sigan libres$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">¿Todavía con ganas de desierto, {{ guest.first_name }}?</h1>
<p>No terminaste tu reserva{% if booking.arrival_date %} para el {{ date(booking.arrival_date) }}{% endif %}. Ya no te guardamos las plazas, pero puede que sigan libres.</p>
{{ button(site.url, "Retomar mi reserva") }}
<p style="font-size:13px;color:#6b6258;">Recibes este correo porque aceptaste nuestras comunicaciones. No te enviaremos otro sobre este tema.</p>
<p>¡Hasta muy pronto bajo las estrellas!<br>El equipo de {{ site.name }}</p>$tpl$),
('cart_abandoned', 'de', $tpl$Ihre Daten in M'ssici sind vielleicht noch frei$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Noch Lust auf die Wüste, {{ guest.first_name }}?</h1>
<p>Sie haben Ihre Buchung{% if booking.arrival_date %} für den {{ date(booking.arrival_date) }}{% endif %} nicht abgeschlossen. Wir halten Ihre Plätze nicht mehr frei, aber vielleicht sind sie noch verfügbar.</p>
{{ button(site.url, "Buchung fortsetzen") }}
<p style="font-size:13px;color:#6b6258;">Sie erhalten diese E-Mail, weil Sie unseren Mitteilungen zugestimmt haben. Zu diesem Thema schreiben wir Ihnen nicht noch einmal.</p>
<p>Bis bald unter den Sternen!<br>Ihr Team von {{ site.name }}</p>$tpl$),
('email_change_code', 'es', $tpl${{ code }}: confirma tu nueva dirección$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Confirma tu nueva dirección</h1>
<p>Introduce este código en tu cuenta de {{ site.name }} para usar esta dirección:</p>
<p style="margin:24px 0;font-family:Georgia,serif;font-size:32px;letter-spacing:8px;color:#1d1a17;" dir="ltr">{{ code }}</p>
<p style="font-size:13px;color:#6b6258;">Válido durante 15 minutos. ¿No has pedido nada? Ignora este correo.</p>
<p>El equipo de {{ site.name }}</p>$tpl$),
('email_change_code', 'de', $tpl${{ code }}: Bestätigen Sie Ihre neue Adresse$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Bestätigen Sie Ihre neue Adresse</h1>
<p>Geben Sie diesen Code in Ihrem {{ site.name }}-Konto ein, um diese Adresse zu verwenden:</p>
<p style="margin:24px 0;font-family:Georgia,serif;font-size:32px;letter-spacing:8px;color:#1d1a17;" dir="ltr">{{ code }}</p>
<p style="font-size:13px;color:#6b6258;">15 Minuten gültig. Sie haben nichts angefordert? Ignorieren Sie diese E-Mail.</p>
<p>Ihr Team von {{ site.name }}</p>$tpl$),
('email_change_notice', 'es', $tpl$Cambio de dirección solicitado en tu cuenta$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Cambio de dirección solicitado</h1>
<p>Hola {{ first_name }}, alguien ha solicitado sustituir la dirección de tu cuenta por <strong>{{ new_email }}</strong>.</p>
<p style="font-size:13px;color:#6b6258;">¿No has sido tú? Protege tu cuenta: cierra la sesión en todos los dispositivos desde Inicio de sesión y seguridad, o responde a este correo.</p>
{{ button(security_url, "Inicio de sesión y seguridad") }}
<p>El equipo de {{ site.name }}</p>$tpl$),
('email_change_notice', 'de', $tpl$Adressänderung für Ihr Konto angefordert$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Adressänderung angefordert</h1>
<p>Hallo {{ first_name }}, es wurde beantragt, die Adresse Ihres Kontos durch <strong>{{ new_email }}</strong> zu ersetzen.</p>
<p style="font-size:13px;color:#6b6258;">Das waren nicht Sie? Schützen Sie Ihr Konto: Melden Sie alle Geräte unter „Anmeldung und Sicherheit“ ab oder antworten Sie auf diese E-Mail.</p>
{{ button(security_url, "Anmeldung und Sicherheit") }}
<p>Ihr Team von {{ site.name }}</p>$tpl$),
('email_verification', 'es', $tpl$Confirma tu dirección de correo electrónico$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Hola {{ user.full_name }}:</h1>
<p>Confirma tu dirección de correo electrónico para completar tu cuenta de {{ site.name }}.</p>
{{ button(action_url, "Confirmar mi dirección") }}
<p>Este enlace es válido hasta el {{ datetime(expires_at) }}.</p>
<p>Si no has creado ninguna cuenta, simplemente ignora este correo.</p>$tpl$),
('email_verification', 'de', $tpl$Bestätigen Sie Ihre E-Mail-Adresse$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Hallo {{ user.full_name }},</h1>
<p>Bitte bestätigen Sie Ihre E-Mail-Adresse, um Ihr {{ site.name }}-Konto fertig einzurichten.</p>
{{ button(action_url, "Adresse bestätigen") }}
<p>Dieser Link ist bis zum {{ datetime(expires_at) }} gültig.</p>
<p>Wenn Sie kein Konto erstellt haben, ignorieren Sie diese E-Mail einfach.</p>$tpl$),
('inquiry_auto_reply', 'es', $tpl$Hemos recibido tu mensaje$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Hola {{ inquiry.name }}:</h1>
<p>Gracias por escribirnos. Hemos recibido tu mensaje y te responderemos en un plazo de 24 horas (a veces algo más en temporada alta).</p>
<p style="margin:16px 0;padding:12px 16px;background-color:#fbf7f0;border-radius:6px;white-space:pre-line;">{% if inquiry.subject %}<strong>{{ inquiry.subject }}</strong>
{% endif %}{{ inquiry.message }}</p>
{% if site.whatsapp %}<p>Para una consulta urgente, escríbenos por WhatsApp al <span dir="ltr">{{ site.whatsapp }}</span>.</p>{% endif %}
<p>¡Hasta muy pronto!<br>El equipo de {{ site.name }}</p>$tpl$),
('inquiry_auto_reply', 'de', $tpl$Wir haben Ihre Nachricht erhalten$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Hallo {{ inquiry.name }},</h1>
<p>Vielen Dank für Ihre Nachricht. Wir haben sie erhalten und antworten Ihnen innerhalb von 24 Stunden (in der Hochsaison manchmal etwas später).</p>
<p style="margin:16px 0;padding:12px 16px;background-color:#fbf7f0;border-radius:6px;white-space:pre-line;">{% if inquiry.subject %}<strong>{{ inquiry.subject }}</strong>
{% endif %}{{ inquiry.message }}</p>
{% if site.whatsapp %}<p>Bei dringenden Fragen schreiben Sie uns per WhatsApp unter <span dir="ltr">{{ site.whatsapp }}</span>.</p>{% endif %}
<p>Bis bald!<br>Ihr Team von {{ site.name }}</p>$tpl$),
('newsletter_confirm', 'es', $tpl$Confirma tu suscripción al boletín de {{ site.name }}$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">¡Solo falta un paso!</h1>
<p>Para recibir nuestras noticias del desierto (ofertas de temporada, eventos, vida en la granja), confirma tu dirección de correo electrónico:</p>
{{ button(confirm_url, "Confirmar mi suscripción") }}
<p>Si no has hecho esta solicitud, simplemente ignora este correo: no recibirás nada de nuestra parte.</p>
<p>El equipo de {{ site.name }}</p>$tpl$),
('newsletter_confirm', 'de', $tpl$Bestätigen Sie Ihr Abonnement des {{ site.name }}-Newsletters$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Nur noch ein Schritt!</h1>
<p>Um Neuigkeiten aus der Wüste zu erhalten (saisonale Angebote, Veranstaltungen, Leben auf dem Hof), bestätigen Sie bitte Ihre E-Mail-Adresse:</p>
{{ button(confirm_url, "Abonnement bestätigen") }}
<p>Wenn Sie das nicht angefordert haben, ignorieren Sie diese E-Mail einfach: Sie erhalten dann nichts von uns.</p>
<p>Ihr Team von {{ site.name }}</p>$tpl$),
('order_cancelled', 'es', $tpl$Pedido {{ order.number }} cancelado$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;color:#1d1a17;">Pedido cancelado</h1>
<p>Hola {{ customer.first_name }}, tu pedido {{ order.number }} ha sido cancelado.{% if order.amount_paid_minor > 0 %} El importe pagado se te reembolsará en tu medio de pago original.{% endif %}</p>
<p>¿Alguna pregunta? Solo tienes que responder a este correo.</p>$tpl$),
('order_cancelled', 'de', $tpl$Bestellung {{ order.number }} storniert$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;color:#1d1a17;">Bestellung storniert</h1>
<p>Hallo {{ customer.first_name }}, Ihre Bestellung {{ order.number }} wurde storniert.{% if order.amount_paid_minor > 0 %} Der bezahlte Betrag wird Ihnen auf Ihr ursprüngliches Zahlungsmittel erstattet.{% endif %}</p>
<p>Haben Sie Fragen? Antworten Sie einfach auf diese E-Mail.</p>$tpl$),
('order_confirmation', 'es', $tpl$Gracias por tu pedido {{ order.number }}$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;color:#1d1a17;">¡Gracias, {{ customer.first_name }}!</h1>
<p>Hemos recibido tu pedido <strong>{{ order.number }}</strong>.</p>
{% include "order_summary.html" %}
<p>{% if order.fulfillment_method == "pickup" %}Te avisaremos en cuanto esté listo para recoger en la tienda del campamento.{% elif order.fulfillment_method == "stay_delivery" %}Te lo llevaremos a tu tienda durante tu estancia.{% else %}Te enviaremos el número de seguimiento en cuanto salga.{% endif %}</p>
{{ button(order.url, "Seguir mi pedido") }}
<p>El equipo de {{ site.name }}</p>
{% include "order_legal.html" %}$tpl$),
('order_confirmation', 'de', $tpl$Vielen Dank für Ihre Bestellung {{ order.number }}$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;color:#1d1a17;">Vielen Dank, {{ customer.first_name }}!</h1>
<p>Wir haben Ihre Bestellung <strong>{{ order.number }}</strong> erhalten.</p>
{% include "order_summary.html" %}
<p>{% if order.fulfillment_method == "pickup" %}Wir benachrichtigen Sie, sobald sie im Laden des Camps zur Abholung bereitliegt.{% elif order.fulfillment_method == "stay_delivery" %}Wir liefern sie während Ihres Aufenthalts an Ihr Zelt.{% else %}Sobald sie versandt ist, senden wir Ihnen die Sendungsnummer.{% endif %}</p>
{{ button(order.url, "Meine Bestellung verfolgen") }}
<p>Ihr Team von {{ site.name }}</p>
{% include "order_legal.html" %}$tpl$),
('order_confirmed_cod', 'es', $tpl$Pedido {{ order.number }} confirmado: pago contra reembolso$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;color:#1d1a17;">Pedido confirmado</h1>
<p>Hola {{ customer.first_name }}, tu pedido <strong>{{ order.number }}</strong> está confirmado. Pagarás <strong>{{ money(order.total_minor, order.currency) }}</strong> en efectivo al repartidor.</p>
{% include "order_summary.html" %}
{{ button(order.url, "Seguir mi pedido") }}$tpl$),
('order_confirmed_cod', 'de', $tpl$Bestellung {{ order.number }} bestätigt: Zahlung bei Lieferung$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;color:#1d1a17;">Bestellung bestätigt</h1>
<p>Hallo {{ customer.first_name }}, Ihre Bestellung <strong>{{ order.number }}</strong> ist bestätigt. Sie zahlen <strong>{{ money(order.total_minor, order.currency) }}</strong> in bar beim Zusteller.</p>
{% include "order_summary.html" %}
{{ button(order.url, "Meine Bestellung verfolgen") }}$tpl$),
('order_delivered', 'es', $tpl$Pedido {{ order.number }} entregado$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;color:#1d1a17;">¡Que lo disfrutes!</h1>
<p>Hola {{ customer.first_name }}, tu pedido {{ order.number }} ha sido entregado. Esperamos que te gusten los productos de nuestra granja.</p>
{{ button(order.url, "Ver mi pedido") }}$tpl$),
('order_delivered', 'de', $tpl$Bestellung {{ order.number }} zugestellt$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;color:#1d1a17;">Guten Appetit!</h1>
<p>Hallo {{ customer.first_name }}, Ihre Bestellung {{ order.number }} wurde zugestellt. Wir hoffen, dass Ihnen die Produkte unseres Hofs schmecken.</p>
{{ button(order.url, "Meine Bestellung ansehen") }}$tpl$),
('order_payment_pending', 'es', $tpl$Pedido {{ order.number }}: pendiente de pago$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;color:#1d1a17;">Tu pedido está reservado</h1>
{% if payment_url %}<p>Hola {{ customer.first_name }}, aquí tienes el enlace para pagar tu pedido <strong>{{ order.number }}</strong> ({{ money(order.total_minor, order.currency) }}) con tarjeta, de forma segura.</p>
{{ button(payment_url, "Pagar mi pedido") }}{% else %}<p>Hola {{ customer.first_name }}, te guardamos los productos hasta el {{ date(order.hold_until) }}. Haz la transferencia de <strong>{{ money(order.total_minor, order.currency) }}</strong> indicando la referencia <strong>{{ order.number }}</strong>.</p>
<p style="margin:16px 0;padding:12px 16px;background-color:#fbf7f0;border-radius:6px;white-space:pre-line;">{{ bank_transfer_details }}</p>{% endif %}
{% include "order_summary.html" %}
{{ button(order.url, "Ver mi pedido") }}$tpl$),
('order_payment_pending', 'de', $tpl$Bestellung {{ order.number }}: Zahlung ausstehend$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;color:#1d1a17;">Ihre Bestellung ist reserviert</h1>
{% if payment_url %}<p>Hallo {{ customer.first_name }}, hier ist der Link, um Ihre Bestellung <strong>{{ order.number }}</strong> ({{ money(order.total_minor, order.currency) }}) sicher mit Karte zu bezahlen.</p>
{{ button(payment_url, "Bestellung bezahlen") }}{% else %}<p>Hallo {{ customer.first_name }}, wir reservieren Ihre Produkte bis zum {{ date(order.hold_until) }}. Bitte überweisen Sie <strong>{{ money(order.total_minor, order.currency) }}</strong> unter Angabe der Referenz <strong>{{ order.number }}</strong>.</p>
<p style="margin:16px 0;padding:12px 16px;background-color:#fbf7f0;border-radius:6px;white-space:pre-line;">{{ bank_transfer_details }}</p>{% endif %}
{% include "order_summary.html" %}
{{ button(order.url, "Meine Bestellung ansehen") }}$tpl$),
('order_ready_for_pickup', 'es', $tpl$Pedido {{ order.number }} listo para recoger$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;color:#1d1a17;">Tu pedido te espera</h1>
<p>Hola {{ customer.first_name }}, tu pedido está listo en {{ fulfillment.location_name }}.</p>
{% if fulfillment.pickup_instructions %}<p>{{ fulfillment.pickup_instructions }}</p>{% endif %}
<p>Código de recogida que debes mostrar: <strong style="font-size:20px;letter-spacing:4px;" dir="ltr">{{ fulfillment.pickup_code }}</strong></p>
{{ button(order.url, "Ver mi pedido") }}$tpl$),
('order_ready_for_pickup', 'de', $tpl$Bestellung {{ order.number }} liegt zur Abholung bereit$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;color:#1d1a17;">Ihre Bestellung wartet auf Sie</h1>
<p>Hallo {{ customer.first_name }}, Ihre Bestellung liegt bereit: {{ fulfillment.location_name }}.</p>
{% if fulfillment.pickup_instructions %}<p>{{ fulfillment.pickup_instructions }}</p>{% endif %}
<p>Bitte zeigen Sie diesen Abholcode vor: <strong style="font-size:20px;letter-spacing:4px;" dir="ltr">{{ fulfillment.pickup_code }}</strong></p>
{{ button(order.url, "Meine Bestellung ansehen") }}$tpl$),
('order_shipped', 'es', $tpl$Tu pedido {{ order.number }} está en camino$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;color:#1d1a17;">¡Ya está en camino!</h1>
<p>Hola {{ customer.first_name }}, tu paquete se ha entregado a {{ fulfillment.carrier or "nuestro transportista" }}.{% if fulfillment.tracking_number %} Número de seguimiento: <strong dir="ltr">{{ fulfillment.tracking_number }}</strong>.{% endif %}</p>
{% if fulfillment.tracking_url %}{{ button(fulfillment.tracking_url, "Seguir el paquete") }}{% else %}{{ button(order.url, "Ver mi pedido") }}{% endif %}$tpl$),
('order_shipped', 'de', $tpl$Ihre Bestellung {{ order.number }} ist unterwegs$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;color:#1d1a17;">Ihr Paket ist unterwegs!</h1>
<p>Hallo {{ customer.first_name }}, Ihr Paket wurde an {{ fulfillment.carrier or "unseren Versanddienstleister" }} übergeben.{% if fulfillment.tracking_number %} Sendungsnummer: <strong dir="ltr">{{ fulfillment.tracking_number }}</strong>.{% endif %}</p>
{% if fulfillment.tracking_url %}{{ button(fulfillment.tracking_url, "Sendung verfolgen") }}{% else %}{{ button(order.url, "Meine Bestellung ansehen") }}{% endif %}$tpl$),
('password_reset', 'es', $tpl$Restablece tu contraseña de {{ site.name }}$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Hola {{ user.full_name }}:</h1>
<p>Hemos recibido una solicitud para restablecer la contraseña de tu cuenta de {{ site.name }}.</p>
{{ button(action_url, "Elegir una nueva contraseña") }}
<p>Este enlace es válido hasta el {{ datetime(expires_at) }} y solo se puede usar una vez.</p>
<p>¿No has hecho esta solicitud? Ignora este correo: tu contraseña no cambiará.</p>$tpl$),
('password_reset', 'de', $tpl$Ihr {{ site.name }}-Passwort zurücksetzen$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Hallo {{ user.full_name }},</h1>
<p>Wir haben eine Anfrage erhalten, das Passwort Ihres {{ site.name }}-Kontos zurückzusetzen.</p>
{{ button(action_url, "Neues Passwort wählen") }}
<p>Dieser Link ist bis zum {{ datetime(expires_at) }} gültig und kann nur einmal verwendet werden.</p>
<p>Sie haben das nicht angefordert? Ignorieren Sie diese E-Mail: Ihr Passwort bleibt unverändert.</p>$tpl$),
('payment_receipt', 'es', $tpl$Recibo de pago — reserva {{ booking.reference }}$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Gracias por tu pago, {{ guest.first_name }}</h1>
<p>Hemos recibido tu pago para la reserva {{ booking.reference }}.</p>
{% set methods = {"cash": "efectivo", "bank_transfer": "transferencia bancaria", "card_terminal": "tarjeta (en el lugar)", "stripe": "tarjeta en línea", "cmi": "tarjeta en línea (CMI)", "paypal": "PayPal", "other": "otro"} %}
<table role="presentation" width="100%" cellpadding="0" cellspacing="0" border="0" dir="{{ dir }}" style="border-collapse:collapse;margin:16px 0;font-size:14px;background-color:#fbf7f0;">
  <tr><td style="padding:10px 16px 4px 16px;color:#6b5e4e;text-align:{{ start }};">Importe</td><td style="padding:10px 16px 4px 16px;font-weight:bold;text-align:{{ end }};">{{ money(payment.amount_minor, payment.currency) }}</td></tr>
  {% if payment.paid_at %}<tr><td style="padding:4px 16px;color:#6b5e4e;text-align:{{ start }};">Fecha</td><td style="padding:4px 16px;text-align:{{ end }};">{{ datetime(payment.paid_at) }}</td></tr>{% endif %}
  <tr><td style="padding:4px 16px;color:#6b5e4e;text-align:{{ start }};">Medio de pago</td><td style="padding:4px 16px;text-align:{{ end }};">{{ methods[payment.provider] if payment.provider in methods else payment.provider }}</td></tr>
  {% if payment.reference %}<tr><td style="padding:4px 16px 10px 16px;color:#6b5e4e;text-align:{{ start }};">Referencia</td><td style="padding:4px 16px 10px 16px;text-align:{{ end }};"><span dir="ltr">{{ payment.reference }}</span></td></tr>{% endif %}
</table>
{% if booking.balance_minor > 0 %}<p>Pendiente de pago: <strong>{{ money(booking.balance_minor, booking.currency) }}</strong>{% if booking.balance_due_on %} antes del {{ date(booking.balance_due_on) }}{% endif %}.</p>{% else %}<p>Tu estancia está totalmente pagada.</p>{% endif %}
{% include "booking_summary.html" %}
{{ button(booking.url, "Ver mi reserva") }}
<p>Gracias por tu confianza,<br>El equipo de {{ site.name }}</p>$tpl$),
('payment_receipt', 'de', $tpl$Zahlungsbeleg — Buchung {{ booking.reference }}$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Vielen Dank für Ihre Zahlung, {{ guest.first_name }}</h1>
<p>Wir haben Ihre Zahlung für die Buchung {{ booking.reference }} erhalten.</p>
{% set methods = {"cash": "Barzahlung", "bank_transfer": "Banküberweisung", "card_terminal": "Karte (vor Ort)", "stripe": "Online-Kartenzahlung", "cmi": "Online-Kartenzahlung (CMI)", "paypal": "PayPal", "other": "Sonstige"} %}
<table role="presentation" width="100%" cellpadding="0" cellspacing="0" border="0" dir="{{ dir }}" style="border-collapse:collapse;margin:16px 0;font-size:14px;background-color:#fbf7f0;">
  <tr><td style="padding:10px 16px 4px 16px;color:#6b5e4e;text-align:{{ start }};">Betrag</td><td style="padding:10px 16px 4px 16px;font-weight:bold;text-align:{{ end }};">{{ money(payment.amount_minor, payment.currency) }}</td></tr>
  {% if payment.paid_at %}<tr><td style="padding:4px 16px;color:#6b5e4e;text-align:{{ start }};">Datum</td><td style="padding:4px 16px;text-align:{{ end }};">{{ datetime(payment.paid_at) }}</td></tr>{% endif %}
  <tr><td style="padding:4px 16px;color:#6b5e4e;text-align:{{ start }};">Zahlungsart</td><td style="padding:4px 16px;text-align:{{ end }};">{{ methods[payment.provider] if payment.provider in methods else payment.provider }}</td></tr>
  {% if payment.reference %}<tr><td style="padding:4px 16px 10px 16px;color:#6b5e4e;text-align:{{ start }};">Referenz</td><td style="padding:4px 16px 10px 16px;text-align:{{ end }};"><span dir="ltr">{{ payment.reference }}</span></td></tr>{% endif %}
</table>
{% if booking.balance_minor > 0 %}<p>Noch zu zahlen: <strong>{{ money(booking.balance_minor, booking.currency) }}</strong>{% if booking.balance_due_on %} bis zum {{ date(booking.balance_due_on) }}{% endif %}.</p>{% else %}<p>Ihr Aufenthalt ist vollständig bezahlt.</p>{% endif %}
{% include "booking_summary.html" %}
{{ button(booking.url, "Meine Buchung ansehen") }}
<p>Vielen Dank für Ihr Vertrauen<br>Ihr Team von {{ site.name }}</p>$tpl$),
('pre_arrival', 'es', $tpl$Tu estancia en M'ssici se acerca: información práctica$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">¡Solo quedan unos días, {{ guest.first_name }}!</h1>
<p>Te esperamos el <strong>{{ date(booking.arrival_date) }}</strong>{% if booking.check_in_from %}, a partir de las {{ booking.check_in_from }}{% endif %}. Aquí tienes todo lo que necesitas saber para llegar con tranquilidad.</p>
<h2 style="margin:24px 0 8px 0;font-family:Georgia,'Times New Roman',serif;font-size:17px;color:#a3461f;">Cómo llegar</h2>
<p>M'ssici está en la carretera N12, entre Rissani y Alnif.</p>
<ul>
<li><strong>Desde Rissani</strong>: sigue la N12 hacia el oeste, en dirección a Alnif y Tazzarine (unos 45 km).</li>
<li><strong>Desde Alnif</strong>: sigue la N12 hacia el este, en dirección a Rissani (unos 45 km).</li>
</ul>
<p>Al llegar al pueblo, llámanos{% if site.phone %} al <span dir="ltr">{{ site.phone }}</span>{% endif %}: saldremos a tu encuentro. ¿Prefieres no conducir? Ofrecemos un traslado en 4x4 desde Rissani, bajo petición.</p>
{% if site.map_url %}{{ button(site.map_url, "Abrir la ruta") }}{% endif %}
<h2 style="margin:24px 0 8px 0;font-family:Georgia,'Times New Roman',serif;font-size:17px;color:#a3461f;">Hora de llegada</h2>
<p>{% if booking.estimated_arrival_time %}Nos indicaste que llegarías hacia las {{ booking.estimated_arrival_time }}. {% endif %}Avísanos si llegas después del anochecer: la carretera es más agradable de día.</p>
<h2 style="margin:24px 0 8px 0;font-family:Georgia,'Times New Roman',serif;font-size:17px;color:#a3461f;">Qué llevar</h2>
<ul>
<li>Ropa de abrigo para la noche: las noches del desierto son frescas, sobre todo de octubre a abril.</li>
<li>Sombrero, gafas de sol y crema solar.</li>
<li>Una linterna frontal.</li>
<li>Calzado cómodo para caminar por la arena.</li>
<li>Algo de dinero en efectivo en dírhams para las compras en el lugar.</li>
</ul>
{% include "booking_summary.html" %}
{{ button(booking.url, "Ver mi reserva") }}
<p>¡Buen viaje y hasta muy pronto!<br>El equipo de {{ site.name }}</p>$tpl$),
('pre_arrival', 'de', $tpl$Ihr Aufenthalt in M'ssici steht bevor: praktische Hinweise$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Nur noch wenige Tage, {{ guest.first_name }}!</h1>
<p>Wir erwarten Sie am <strong>{{ date(booking.arrival_date) }}</strong>{% if booking.check_in_from %} ab {{ booking.check_in_from }} Uhr{% endif %}. Hier finden Sie alles, was Sie für eine entspannte Anreise wissen müssen.</p>
<h2 style="margin:24px 0 8px 0;font-family:Georgia,'Times New Roman',serif;font-size:17px;color:#a3461f;">Anreise</h2>
<p>M'ssici liegt an der Straße N12 zwischen Rissani und Alnif.</p>
<ul>
<li><strong>Von Rissani</strong>: Folgen Sie der N12 nach Westen in Richtung Alnif und Tazzarine (ca. 45 km).</li>
<li><strong>Von Alnif</strong>: Folgen Sie der N12 nach Osten in Richtung Rissani (ca. 45 km).</li>
</ul>
<p>Rufen Sie uns an, wenn Sie im Dorf ankommen{% if site.phone %} (<span dir="ltr">{{ site.phone }}</span>){% endif %}: Wir kommen Ihnen entgegen. Sie möchten lieber nicht selbst fahren? Auf Anfrage holen wir Sie mit dem Geländewagen in Rissani ab.</p>
{% if site.map_url %}{{ button(site.map_url, "Route öffnen") }}{% endif %}
<h2 style="margin:24px 0 8px 0;font-family:Georgia,'Times New Roman',serif;font-size:17px;color:#a3461f;">Ankunftszeit</h2>
<p>{% if booking.estimated_arrival_time %}Sie haben uns eine Ankunft gegen {{ booking.estimated_arrival_time }} Uhr angekündigt. {% endif %}Sagen Sie uns Bescheid, wenn Sie nach Einbruch der Dunkelheit ankommen: Die Straße fährt sich bei Tageslicht angenehmer.</p>
<h2 style="margin:24px 0 8px 0;font-family:Georgia,'Times New Roman',serif;font-size:17px;color:#a3461f;">Was Sie mitbringen sollten</h2>
<ul>
<li>Warme Kleidung für den Abend: Die Wüstennächte sind kühl, vor allem von Oktober bis April.</li>
<li>Hut, Sonnenbrille und Sonnencreme.</li>
<li>Eine Stirnlampe.</li>
<li>Bequeme Schuhe zum Gehen im Sand.</li>
<li>Etwas Bargeld in Dirham für Einkäufe vor Ort.</li>
</ul>
{% include "booking_summary.html" %}
{{ button(booking.url, "Meine Buchung ansehen") }}
<p>Gute Fahrt und bis ganz bald!<br>Ihr Team von {{ site.name }}</p>$tpl$),
('precheckin_reminder', 'es', $tpl$Ahorra tiempo a tu llegada: ficha de viajeros en línea ({{ booking.reference }})$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Prepara tu llegada, {{ guest.first_name }}</h1>
<p>La ley marroquí nos obliga a registrar a cada viajero (ficha de policía). Rellénala en línea en dos minutos: nombre, nacionalidad, fecha de nacimiento y documento de identidad de cada adulto. A tu llegada, solo quedará tomar el té.</p>
{{ button(booking.url, "Rellenar la ficha") }}
<p style="font-size:13px;color:#6b6258;">Los números de tus documentos de identidad se cifran y se eliminan al terminar el plazo legal de conservación.</p>
<p>¡Hasta muy pronto bajo las estrellas!<br>El equipo de {{ site.name }}</p>$tpl$),
('precheckin_reminder', 'de', $tpl$Sparen Sie Zeit bei der Ankunft: Gästeregistrierung online ({{ booking.reference }})$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Bereiten Sie Ihre Ankunft vor, {{ guest.first_name }}</h1>
<p>Das marokkanische Gesetz verpflichtet uns, jeden Gast zu registrieren (Meldeschein). Füllen Sie ihn in zwei Minuten online aus: Name, Staatsangehörigkeit, Geburtsdatum und Ausweisdokument jedes Erwachsenen. Bei Ihrer Ankunft bleibt dann nur noch Zeit für einen Tee.</p>
{{ button(booking.url, "Meldeschein ausfüllen") }}
<p style="font-size:13px;color:#6b6258;">Ihre Ausweisnummern werden verschlüsselt und nach Ablauf der gesetzlichen Aufbewahrungsfrist gelöscht.</p>
<p>Bis bald unter den Sternen!<br>Ihr Team von {{ site.name }}</p>$tpl$),
('refund_issued', 'es', $tpl$Reembolso de {{ money(refund.amount_minor, refund.currency) }} para {{ order.number }}$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;color:#1d1a17;">Reembolso realizado</h1>
<p>Hola {{ customer.first_name }}, te hemos reembolsado <strong>{{ money(refund.amount_minor, refund.currency) }}</strong> por el pedido {{ order.number }}. Según tu banco, aparecerá en un plazo de 5 a 10 días.</p>
{{ button(order.url, "Ver mi pedido") }}$tpl$),
('refund_issued', 'de', $tpl$Erstattung von {{ money(refund.amount_minor, refund.currency) }} für {{ order.number }}$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;color:#1d1a17;">Erstattung durchgeführt</h1>
<p>Hallo {{ customer.first_name }}, wir haben Ihnen <strong>{{ money(refund.amount_minor, refund.currency) }}</strong> für die Bestellung {{ order.number }} erstattet. Je nach Bank erscheint der Betrag innerhalb von 5 bis 10 Tagen.</p>
{{ button(order.url, "Meine Bestellung ansehen") }}$tpl$),
('refund_receipt', 'es', $tpl$Reembolso de {{ money(refund.amount_minor, refund.currency) }} — {{ booking.reference }}$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Tu reembolso está en camino</h1>
<p>Hola {{ guest.first_name }}, te hemos reembolsado <strong>{{ money(refund.amount_minor, refund.currency) }}</strong> en tu medio de pago original. Según tu banco, el importe aparecerá en un plazo de 5 a 10 días hábiles.</p>
{{ button(booking.url, "Ver mi reserva") }}
<p>¿Alguna pregunta? Solo tienes que responder a este correo{% if site.whatsapp %} o escribirnos por WhatsApp al <span dir="ltr">{{ site.whatsapp }}</span>{% endif %}.</p>
<p>¡Hasta muy pronto bajo las estrellas!<br>El equipo de {{ site.name }}</p>$tpl$),
('refund_receipt', 'de', $tpl$Erstattung von {{ money(refund.amount_minor, refund.currency) }} — {{ booking.reference }}$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Ihre Erstattung ist unterwegs</h1>
<p>Hallo {{ guest.first_name }}, wir haben <strong>{{ money(refund.amount_minor, refund.currency) }}</strong> auf Ihr ursprüngliches Zahlungsmittel erstattet. Je nach Bank erscheint der Betrag innerhalb von 5 bis 10 Werktagen.</p>
{{ button(booking.url, "Meine Buchung ansehen") }}
<p>Haben Sie Fragen? Antworten Sie einfach auf diese E-Mail{% if site.whatsapp %} oder schreiben Sie uns per WhatsApp unter <span dir="ltr">{{ site.whatsapp }}</span>{% endif %}.</p>
<p>Bis bald unter den Sternen!<br>Ihr Team von {{ site.name }}</p>$tpl$),
('return_update', 'es', $tpl$Devolución {{ order_return.number }}: {{ order_return.status_label }}$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;color:#1d1a17;">Tu solicitud de devolución</h1>
<p>Hola {{ customer.first_name }}, el estado de tu devolución {{ order_return.number }} (pedido {{ order.number }}) es ahora: <strong>{{ order_return.status_label }}</strong>.</p>
{% if order_return.staff_note %}<p style="margin:16px 0;padding:12px 16px;background-color:#fbf7f0;border-radius:6px;">{{ order_return.staff_note }}</p>{% endif %}
{{ button(order.url, "Ver mi pedido") }}$tpl$),
('return_update', 'de', $tpl$Rücksendung {{ order_return.number }}: {{ order_return.status_label }}$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;color:#1d1a17;">Ihre Rücksendeanfrage</h1>
<p>Hallo {{ customer.first_name }}, der Status Ihrer Rücksendung {{ order_return.number }} (Bestellung {{ order.number }}) lautet jetzt: <strong>{{ order_return.status_label }}</strong>.</p>
{% if order_return.staff_note %}<p style="margin:16px 0;padding:12px 16px;background-color:#fbf7f0;border-radius:6px;">{{ order_return.staff_note }}</p>{% endif %}
{{ button(order.url, "Meine Bestellung ansehen") }}$tpl$),
('review_request', 'es', $tpl$¿Qué tal tu estancia en M'ssici?$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">¡Gracias por tu visita, {{ guest.first_name }}!</h1>
<p>Esperamos que guardes un bonito recuerdo de tus noches bajo las estrellas de M'ssici. Tu opinión es muy importante para nuestro pequeño equipo y ayuda a otros viajeros a descubrirnos.</p>
{{ button(booking.review_url, "Dar mi opinión") }}
<p>Solo te llevará dos minutos. ¡Gracias de antemano, y esperamos volver a verte!</p>
<p>El equipo de {{ site.name }}</p>$tpl$),
('review_request', 'de', $tpl$Wie war Ihr Aufenthalt in M'ssici?$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Danke für Ihren Besuch, {{ guest.first_name }}!</h1>
<p>Wir hoffen, Sie behalten Ihre Nächte unter dem Sternenhimmel von M'ssici in schöner Erinnerung. Ihre Meinung bedeutet unserem kleinen Team sehr viel und hilft anderen Reisenden, uns zu entdecken.</p>
{{ button(booking.review_url, "Bewertung abgeben") }}
<p>Es dauert nur zwei Minuten. Vielen Dank im Voraus, und wir freuen uns auf ein Wiedersehen!</p>
<p>Ihr Team von {{ site.name }}</p>$tpl$),
('security_email_changed', 'es', $tpl$La dirección de tu cuenta de {{ site.name }} ha cambiado$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Dirección modificada</h1>
<p>Hola {{ first_name }}, la dirección de tu cuenta es ahora <strong>{{ new_email }}</strong> (antes: {{ old_email }}).</p>
<p style="font-size:13px;color:#6b6258;">¿No has sido tú? Protege tu cuenta: cierra la sesión en todos los dispositivos desde Inicio de sesión y seguridad, o responde a este correo.</p>
{{ button(security_url, "Inicio de sesión y seguridad") }}
<p>El equipo de {{ site.name }}</p>$tpl$),
('security_email_changed', 'de', $tpl$Die Adresse Ihres {{ site.name }}-Kontos wurde geändert$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Adresse geändert</h1>
<p>Hallo {{ first_name }}, die Adresse Ihres Kontos lautet jetzt <strong>{{ new_email }}</strong> (vorher: {{ old_email }}).</p>
<p style="font-size:13px;color:#6b6258;">Das waren nicht Sie? Schützen Sie Ihr Konto: Melden Sie alle Geräte unter „Anmeldung und Sicherheit“ ab oder antworten Sie auf diese E-Mail.</p>
{{ button(security_url, "Anmeldung und Sicherheit") }}
<p>Ihr Team von {{ site.name }}</p>$tpl$),
('security_identity_linked', 'es', $tpl${{ provider }} está vinculado a tu cuenta de {{ site.name }}$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Cuenta de {{ provider }} vinculada</h1>
<p>Hola {{ first_name }}, a partir de ahora puedes iniciar sesión con {{ provider }}.</p>
<p style="font-size:13px;color:#6b6258;">¿No has sido tú? Protege tu cuenta: cierra la sesión en todos los dispositivos desde Inicio de sesión y seguridad, o responde a este correo.</p>
{{ button(security_url, "Inicio de sesión y seguridad") }}
<p>El equipo de {{ site.name }}</p>$tpl$),
('security_identity_linked', 'de', $tpl${{ provider }} ist jetzt mit Ihrem {{ site.name }}-Konto verknüpft$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">{{ provider }}-Konto verknüpft</h1>
<p>Hallo {{ first_name }}, Sie können sich ab sofort mit {{ provider }} anmelden.</p>
<p style="font-size:13px;color:#6b6258;">Das waren nicht Sie? Schützen Sie Ihr Konto: Melden Sie alle Geräte unter „Anmeldung und Sicherheit“ ab oder antworten Sie auf diese E-Mail.</p>
{{ button(security_url, "Anmeldung und Sicherheit") }}
<p>Ihr Team von {{ site.name }}</p>$tpl$),
('security_new_device', 'es', $tpl$Nuevo inicio de sesión en tu cuenta de {{ site.name }}$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Nuevo inicio de sesión</h1>
<p>Hola {{ first_name }}, tu cuenta se acaba de usar desde un nuevo dispositivo:</p>
<p><strong>{{ device }}</strong><br>{{ datetime(when) }}</p>
<p style="font-size:13px;color:#6b6258;">¿No has sido tú? Protege tu cuenta: cierra la sesión en todos los dispositivos desde Inicio de sesión y seguridad, o responde a este correo.</p>
{{ button(security_url, "Inicio de sesión y seguridad") }}
<p>El equipo de {{ site.name }}</p>$tpl$),
('security_new_device', 'de', $tpl$Neue Anmeldung bei Ihrem {{ site.name }}-Konto$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Neue Anmeldung</h1>
<p>Hallo {{ first_name }}, Ihr Konto wurde gerade von einem neuen Gerät aus verwendet:</p>
<p><strong>{{ device }}</strong><br>{{ datetime(when) }}</p>
<p style="font-size:13px;color:#6b6258;">Das waren nicht Sie? Schützen Sie Ihr Konto: Melden Sie alle Geräte unter „Anmeldung und Sicherheit“ ab oder antworten Sie auf diese E-Mail.</p>
{{ button(security_url, "Anmeldung und Sicherheit") }}
<p>Ihr Team von {{ site.name }}</p>$tpl$),
('security_passkey_added', 'es', $tpl$Se ha añadido una llave de acceso a tu cuenta$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Llave de acceso añadida</h1>
<p>Hola {{ first_name }}, ahora puedes iniciar sesión con una nueva llave de acceso (passkey).</p>
<p style="font-size:13px;color:#6b6258;">¿No has sido tú? Protege tu cuenta: cierra la sesión en todos los dispositivos desde Inicio de sesión y seguridad, o responde a este correo.</p>
{{ button(security_url, "Inicio de sesión y seguridad") }}
<p>El equipo de {{ site.name }}</p>$tpl$),
('security_passkey_added', 'de', $tpl$Ihrem Konto wurde ein Passkey hinzugefügt$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Passkey hinzugefügt</h1>
<p>Hallo {{ first_name }}, mit einem neuen Passkey kann man sich jetzt bei Ihrem Konto anmelden.</p>
<p style="font-size:13px;color:#6b6258;">Das waren nicht Sie? Schützen Sie Ihr Konto: Melden Sie alle Geräte unter „Anmeldung und Sicherheit“ ab oder antworten Sie auf diese E-Mail.</p>
{{ button(security_url, "Anmeldung und Sicherheit") }}
<p>Ihr Team von {{ site.name }}</p>$tpl$),
('security_password_changed', 'es', $tpl$Tu contraseña de {{ site.name }} ha cambiado$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Contraseña {% if change == 'added' %}añadida{% elif change == 'removed' %}eliminada{% else %}modificada{% endif %}</h1>
<p>Hola {{ first_name }}, la contraseña de tu cuenta se acaba de {% if change == 'added' %}añadir{% elif change == 'removed' %}eliminar{% else %}modificar{% endif %}.</p>
<p style="font-size:13px;color:#6b6258;">¿No has sido tú? Protege tu cuenta: cierra la sesión en todos los dispositivos desde Inicio de sesión y seguridad, o responde a este correo.</p>
{{ button(security_url, "Inicio de sesión y seguridad") }}
<p>El equipo de {{ site.name }}</p>$tpl$),
('security_password_changed', 'de', $tpl$Ihr {{ site.name }}-Passwort wurde geändert$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Passwort {% if change == 'added' %}hinzugefügt{% elif change == 'removed' %}entfernt{% else %}geändert{% endif %}</h1>
<p>Hallo {{ first_name }}, das Passwort Ihres Kontos wurde soeben {% if change == 'added' %}hinzugefügt{% elif change == 'removed' %}entfernt{% else %}geändert{% endif %}.</p>
<p style="font-size:13px;color:#6b6258;">Das waren nicht Sie? Schützen Sie Ihr Konto: Melden Sie alle Geräte unter „Anmeldung und Sicherheit“ ab oder antworten Sie auf diese E-Mail.</p>
{{ button(security_url, "Anmeldung und Sicherheit") }}
<p>Ihr Team von {{ site.name }}</p>$tpl$),
('sign_in_code', 'es', $tpl${{ code }} es tu código de acceso a {{ site.name }}$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Tu código de acceso</h1>
<p>Introduce este código para iniciar sesión o crear tu cuenta:</p>
<p style="margin:24px 0;font-family:Georgia,serif;font-size:32px;letter-spacing:8px;color:#1d1a17;" dir="ltr">{{ code }}</p>
<p>O usa este enlace, válido durante {{ minutes }} minutos:</p>
{{ button(link, "Iniciar sesión") }}
<p style="font-size:13px;color:#6b6258;">¿No has pedido nada? Ignora este correo: nadie puede iniciar sesión sin este código.</p>
<p>El equipo de {{ site.name }}</p>$tpl$),
('sign_in_code', 'de', $tpl${{ code }} ist Ihr Anmeldecode für {{ site.name }}$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;line-height:1.3;color:#1d1a17;">Ihr Anmeldecode</h1>
<p>Geben Sie diesen Code ein, um sich anzumelden oder Ihr Konto zu erstellen:</p>
<p style="margin:24px 0;font-family:Georgia,serif;font-size:32px;letter-spacing:8px;color:#1d1a17;" dir="ltr">{{ code }}</p>
<p>Oder verwenden Sie diesen Link, der {{ minutes }} Minuten gültig ist:</p>
{{ button(link, "Anmelden") }}
<p style="font-size:13px;color:#6b6258;">Sie haben nichts angefordert? Ignorieren Sie diese E-Mail: Ohne diesen Code kann sich niemand anmelden.</p>
<p>Ihr Team von {{ site.name }}</p>$tpl$),
('withdrawal_acknowledgment', 'es', $tpl$Acuse de recibo de tu desistimiento {{ order_return.number }}$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;color:#1d1a17;">Tu desistimiento ha quedado registrado</h1>
<p>Hola {{ customer.first_name }}, acusamos recibo de tu solicitud de desistimiento {{ order_return.number }} para el pedido {{ order.number }}, recibida el {{ date(order_return.requested_at) }}.</p>
<p>Devuelve los productos en un plazo de 14 días a la dirección indicada a continuación. Te reembolsaremos como muy tarde el {{ date(withdrawal.refund_due_by) }}, gastos de envío estándar incluidos; el reembolso puede aplazarse hasta que recibamos los productos.</p>
<p style="margin:16px 0;padding:12px 16px;background-color:#fbf7f0;border-radius:6px;">{{ seller.legal_name }}<br>{{ seller.address }}</p>
{{ button(order.url, "Ver mi pedido") }}$tpl$),
('withdrawal_acknowledgment', 'de', $tpl$Eingangsbestätigung Ihres Widerrufs {{ order_return.number }}$tpl$, $tpl$<h1 style="margin:0 0 16px 0;font-family:Georgia,'Times New Roman',serif;font-size:22px;color:#1d1a17;">Ihr Widerruf ist eingegangen</h1>
<p>Hallo {{ customer.first_name }}, wir bestätigen den Eingang Ihres Widerrufs {{ order_return.number }} für die Bestellung {{ order.number }}, eingegangen am {{ date(order_return.requested_at) }}.</p>
<p>Senden Sie die Produkte bitte innerhalb von 14 Tagen an die unten angegebene Adresse zurück. Wir erstatten Ihnen den Betrag spätestens am {{ date(withdrawal.refund_due_by) }}, einschließlich der Standardversandkosten; die Erstattung kann bis zum Eingang der Produkte zurückgehalten werden.</p>
<p style="margin:16px 0;padding:12px 16px;background-color:#fbf7f0;border-radius:6px;">{{ seller.legal_name }}<br>{{ seller.address }}</p>
{{ button(order.url, "Meine Bestellung ansehen") }}$tpl$)
) AS v (code, locale, subject, body_html)
JOIN email_templates e ON e.code = v.code
ON CONFLICT (email_template_id, locale) DO UPDATE
    SET subject = EXCLUDED.subject, body_html = EXCLUDED.body_html, body_text = EXCLUDED.body_text,
        created_at = EXCLUDED.created_at, updated_at = EXCLUDED.updated_at
    WHERE t.subject LIKE '[seed] %';
