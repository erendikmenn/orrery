-- Contract: data-model 12; campaign IO 4.2.
SELECT table_name, column_name, data_type, udt_name, is_nullable, ordinal_position
FROM information_schema.columns WHERE table_schema = 'public'
ORDER BY table_name, ordinal_position
