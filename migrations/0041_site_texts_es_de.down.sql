-- Removes only the values 0041 wrote and nobody changed since.
UPDATE settings SET value = value - 'es'
WHERE (key = 'site.tagline' AND value->>'es' = 'Camping en el corazón del desierto, en M''ssici')
   OR (key = 'contact.address' AND value->>'es' = 'M''ssici, cerca de Alnif y Rissani, Marruecos');
UPDATE settings SET value = value - 'de'
WHERE (key = 'site.tagline' AND value->>'de' = 'Camping im Herzen der Wüste, in M''ssici')
   OR (key = 'contact.address' AND value->>'de' = 'M''ssici, nahe Alnif und Rissani, Marokko');
