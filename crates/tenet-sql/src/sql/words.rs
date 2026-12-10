//! The words the lexer and the completion know, upper case and sorted: looked up by binary
//! search on an upper-cased copy kept on the stack.

pub static KEYWORDS: &[&str] = &[
    "ACCESSIBLE", "ACTION", "ADD", "AFTER", "AGAINST", "AGGREGATE", "ALGORITHM", "ALL", "ALTER", "ALWAYS",
    "ANALYZE", "AND", "ANY", "AS", "ASC", "ASCII", "AT", "AUTOCOMMIT", "AUTO_INCREMENT", "AVG_ROW_LENGTH",
    "BEFORE", "BEGIN", "BETWEEN", "BINLOG", "BOTH", "BTREE", "BY", "CACHE", "CALL", "CASCADE",
    "CASCADED", "CASE", "CHAIN", "CHANGE", "CHARACTER", "CHARSET", "CHECK", "CHECKSUM", "CLOSE", "COLLATE",
    "COLLATION", "COLUMN", "COLUMNS", "COMMENT", "COMMIT", "COMMITTED", "COMPACT", "COMPRESSED", "CONCURRENT", "CONDITION",
    "CONSISTENT", "CONSTRAINT", "CONTAINS", "CONTINUE", "CONVERT", "CREATE", "CROSS", "CUBE", "CURRENT", "CURRENT_DATE",
    "CURRENT_TIME", "CURRENT_TIMESTAMP", "CURRENT_USER", "CURSOR", "DATA", "DATABASE", "DATABASES", "DAY", "DAY_HOUR", "DAY_MINUTE",
    "DAY_SECOND", "DEALLOCATE", "DECLARE", "DEFAULT", "DEFINER", "DELAYED", "DELAY_KEY_WRITE", "DELETE", "DELIMITER", "DESC",
    "DESCRIBE", "DETERMINISTIC", "DISABLE", "DISCARD", "DISTINCT", "DISTINCTROW", "DIV", "DO", "DROP", "DUAL",
    "DUMPFILE", "DUPLICATE", "DYNAMIC", "EACH", "ELSE", "ELSEIF", "ENABLE", "ENCLOSED", "END", "ENGINE",
    "ENGINES", "ESCAPE", "ESCAPED", "EVENT", "EVENTS", "EVERY", "EXCEPT", "EXCHANGE", "EXECUTE", "EXISTS",
    "EXIT", "EXPLAIN", "EXTENDED", "FALSE", "FETCH", "FIELDS", "FIRST", "FLUSH", "FOLLOWING", "FOR",
    "FORCE", "FOREIGN", "FORMAT", "FOUND", "FROM", "FULL", "FULLTEXT", "FUNCTION", "FUNCTIONS", "GENERATED",
    "GLOBAL", "GRANT", "GRANTS", "GROUP", "GROUPING", "HANDLER", "HASH", "HAVING", "HIGH_PRIORITY", "HOUR",
    "HOUR_MINUTE", "HOUR_SECOND", "IDENTIFIED", "IF", "IGNORE", "IMMEDIATE", "IN", "INDEX", "INDEXES", "INFILE",
    "INNER", "INOUT", "INPLACE", "INSERT", "INSERT_METHOD", "INSTANT", "INTERSECT", "INTERVAL", "INTO", "INVISIBLE",
    "INVOKER", "IS", "ISOLATION", "ITERATE", "JOIN", "JSON_TABLE", "KEY", "KEYS", "KILL", "LAST",
    "LATERAL", "LEADING", "LEAVE", "LEFT", "LEVEL", "LIKE", "LIMIT", "LINES", "LOAD", "LOCAL",
    "LOCK", "LOCKED", "LOGS", "LOOP", "LOW_PRIORITY", "MASTER", "MATCH", "MAXVALUE", "MAX_ROWS", "MEDIUM",
    "MERGE", "MICROSECOND", "MINUTE", "MINUTE_SECOND", "MIN_ROWS", "MODE", "MODIFIES", "MODIFY", "MONTH", "NAMES",
    "NATURAL", "NEXT", "NO", "NONE", "NOT", "NOWAIT", "NO_WRITE_TO_BINLOG", "NULL", "NULLS", "OF",
    "OFFSET", "ON", "ONLY", "OPEN", "OPTIMIZE", "OPTION", "OPTIONALLY", "OR", "ORDER", "OTHERS",
    "OUT", "OUTER", "OUTFILE", "OVER", "OWNER", "PACK_KEYS", "PARSER", "PARTIAL", "PARTITION", "PARTITIONING",
    "PARTITIONS", "PASSWORD", "PERSIST", "PRECEDING", "PREPARE", "PRIMARY", "PRIVILEGES", "PROCEDURE", "PROCESS", "PROCESSLIST",
    "PURGE", "QUARTER", "QUERY", "QUICK", "RANGE", "READ", "READS", "REBUILD", "RECURSIVE", "REDUNDANT",
    "REFERENCES", "REGEXP", "RELEASE", "RELOAD", "RENAME", "REORGANIZE", "REPAIR", "REPEAT", "REPEATABLE", "REPLACE",
    "REQUIRE", "RESET", "RESIGNAL", "RESTRICT", "RETURN", "RETURNING", "RETURNS", "REVOKE", "RIGHT", "RLIKE",
    "ROLE", "ROLLBACK", "ROLLUP", "ROUTINE", "ROW", "ROWS", "ROW_FORMAT", "SAVEPOINT", "SCHEMA", "SCHEMAS",
    "SECOND", "SECURITY", "SELECT", "SEPARATOR", "SEQUENCE", "SERIALIZABLE", "SESSION", "SET", "SHARE", "SHOW",
    "SHUTDOWN", "SIGNAL", "SIMPLE", "SKIP", "SLAVE", "SNAPSHOT", "SOME", "SONAME", "SPATIAL", "SQL",
    "SQLEXCEPTION", "SQLSTATE", "SQLWARNING", "SQL_BIG_RESULT", "SQL_CALC_FOUND_ROWS", "SQL_NO_CACHE", "SQL_SMALL_RESULT", "START", "STARTING", "STATS_PERSISTENT",
    "STATUS", "STOP", "STORAGE", "STORED", "STRAIGHT_JOIN", "SUBPARTITION", "SUPER", "SYSTEM_TIME", "TABLE", "TABLES",
    "TABLESPACE", "TEMPORARY", "TEMPTABLE", "TERMINATED", "THEN", "TIES", "TO", "TRAILING", "TRANSACTION", "TRIGGER",
    "TRIGGERS", "TRUE", "TRUNCATE", "TYPE", "UNBOUNDED", "UNCOMMITTED", "UNDEFINED", "UNDO", "UNION", "UNIQUE",
    "UNLOCK", "UNSIGNED", "UNTIL", "UPDATE", "USAGE", "USE", "USER", "USING", "UTC_DATE", "UTC_TIME",
    "UTC_TIMESTAMP", "VALUE", "VALUES", "VARIABLES", "VERSIONING", "VIEW", "VIRTUAL", "VISIBLE", "WAIT", "WARNINGS",
    "WEEK", "WHEN", "WHERE", "WHILE", "WINDOW", "WITH", "WITHOUT", "WORK", "WRITE", "XA",
    "XOR", "YEAR_MONTH", "ZEROFILL",
];

pub static TYPES: &[&str] = &[
    "BIGINT", "BINARY", "BIT", "BLOB", "BOOL", "BOOLEAN", "CHAR", "DATE", "DATETIME", "DEC",
    "DECIMAL", "DOUBLE", "ENUM", "FIXED", "FLOAT", "GEOMETRY", "INET4", "INET6", "INT", "INTEGER",
    "JSON", "LINESTRING", "LONGBLOB", "LONGTEXT", "MEDIUMBLOB", "MEDIUMINT", "MEDIUMTEXT", "NCHAR", "NUMERIC", "NVARCHAR",
    "POINT", "POLYGON", "REAL", "SERIAL", "SMALLINT", "TEXT", "TIME", "TIMESTAMP", "TINYBLOB", "TINYINT",
    "TINYTEXT", "UUID", "VARBINARY", "VARCHAR", "VECTOR", "YEAR",
];

pub static FUNCTIONS: &[&str] = &[
    "ABS", "ACOS", "ADDDATE", "ADDTIME", "AES_DECRYPT", "AES_ENCRYPT", "ANY_VALUE", "ASIN", "ATAN", "ATAN2",
    "AVG", "BENCHMARK", "BIN", "BIN_TO_UUID", "BIT_AND", "BIT_COUNT", "BIT_LENGTH", "BIT_OR", "BIT_XOR", "CAST",
    "CEIL", "CEILING", "CHARACTER_LENGTH", "CHAR_LENGTH", "COALESCE", "COERCIBILITY", "COLUMN_JSON", "CONCAT", "CONCAT_WS", "CONNECTION_ID",
    "CONV", "CONVERT_TZ", "COS", "COT", "COUNT", "CRC32", "CUME_DIST", "CURDATE", "CURTIME", "DATABASE",
    "DATEDIFF", "DATE_ADD", "DATE_FORMAT", "DATE_SUB", "DAYNAME", "DAYOFMONTH", "DAYOFWEEK", "DAYOFYEAR", "DEGREES", "DENSE_RANK",
    "ELT", "EXP", "EXPORT_SET", "EXTRACT", "FIELD", "FIND_IN_SET", "FIRST_VALUE", "FLOOR", "FORMAT", "FOUND_ROWS",
    "FROM_BASE64", "FROM_DAYS", "FROM_UNIXTIME", "GET_FORMAT", "GET_LOCK", "GREATEST", "GROUP_CONCAT", "HEX", "HOUR", "IF",
    "IFNULL", "INET_ATON", "INET_NTOA", "INSERT", "INSTR", "ISNULL", "IS_FREE_LOCK", "IS_USED_LOCK", "JSON_ARRAY", "JSON_ARRAYAGG",
    "JSON_ARRAY_APPEND", "JSON_CONTAINS", "JSON_CONTAINS_PATH", "JSON_DEPTH", "JSON_EXTRACT", "JSON_INSERT", "JSON_KEYS", "JSON_LENGTH", "JSON_MERGE_PATCH", "JSON_MERGE_PRESERVE",
    "JSON_OBJECT", "JSON_OBJECTAGG", "JSON_OVERLAPS", "JSON_PRETTY", "JSON_QUOTE", "JSON_REMOVE", "JSON_REPLACE", "JSON_SEARCH", "JSON_SET", "JSON_TYPE",
    "JSON_UNQUOTE", "JSON_VALID", "JSON_VALUE", "LAG", "LAST_DAY", "LAST_INSERT_ID", "LAST_VALUE", "LCASE", "LEAD", "LEAST",
    "LEFT", "LENGTH", "LN", "LOAD_FILE", "LOCALTIME", "LOCALTIMESTAMP", "LOCATE", "LOG", "LOG10", "LOG2",
    "LOWER", "LPAD", "LTRIM", "MAKEDATE", "MAKETIME", "MAKE_SET", "MAX", "MD5", "MICROSECOND", "MID",
    "MIN", "MINUTE", "MOD", "MONTH", "MONTHNAME", "NOW", "NTH_VALUE", "NTILE", "NULLIF", "OCT",
    "OCTET_LENGTH", "ORD", "PERCENT_RANK", "PERIOD_ADD", "PERIOD_DIFF", "PI", "POSITION", "POW", "POWER", "QUARTER",
    "QUOTE", "RADIANS", "RAND", "RANDOM_BYTES", "RANK", "REGEXP_INSTR", "REGEXP_LIKE", "REGEXP_REPLACE", "REGEXP_SUBSTR", "RELEASE_LOCK",
    "REPEAT", "REPLACE", "REVERSE", "RIGHT", "ROUND", "ROW_COUNT", "ROW_NUMBER", "RPAD", "RTRIM", "SCHEMA",
    "SECOND", "SEC_TO_TIME", "SHA1", "SHA2", "SIGN", "SIN", "SLEEP", "SOUNDEX", "SPACE", "SQRT",
    "STD", "STDDEV", "STRCMP", "STR_TO_DATE", "SUBDATE", "SUBSTR", "SUBSTRING", "SUBSTRING_INDEX", "SUBTIME", "SUM",
    "SYSDATE", "TAN", "TIMEDIFF", "TIMESTAMPADD", "TIMESTAMPDIFF", "TIME_FORMAT", "TIME_TO_SEC", "TO_BASE64", "TO_DAYS", "TO_SECONDS",
    "TRIM", "TRUNCATE", "UCASE", "UNCOMPRESS", "UNHEX", "UNIX_TIMESTAMP", "UPPER", "USER", "UTC_DATE", "UTC_TIMESTAMP",
    "UUID", "UUID_SHORT", "UUID_TO_BIN", "VALUES", "VARIANCE", "VAR_POP", "VAR_SAMP", "VERSION", "WEEK", "WEEKDAY",
    "WEEKOFYEAR", "YEAR", "YEARWEEK",
];

pub static CLAUSE_KEYWORDS: &[&str] = &[
    "AND", "AS", "BETWEEN", "BY", "CASE", "DISTINCT", "ELSE", "END", "EXISTS", "FROM",
    "IN", "INTO", "IS", "JOIN", "LIKE", "NOT", "ON", "OR", "SELECT", "SET",
    "THEN", "USING", "VALUES", "WHEN", "WHERE", "WITH",
];

/// `word` upper-cased into `buf`, or None if it is too long or not ASCII (no SQL word is).
fn upper<'a>(word: &str, buf: &'a mut [u8; 40]) -> Option<&'a str> {
    let bytes = word.as_bytes();
    if bytes.len() > buf.len() || !word.is_ascii() {
        return None;
    }
    for (i, b) in bytes.iter().enumerate() {
        buf[i] = b.to_ascii_uppercase();
    }
    std::str::from_utf8(&buf[..bytes.len()]).ok()
}

fn contains(list: &[&str], word: &str) -> bool {
    let mut buf = [0u8; 40];
    upper(word, &mut buf).is_some_and(|w| list.binary_search(&w).is_ok())
}

pub fn is_keyword(word: &str) -> bool {
    contains(KEYWORDS, word)
}

pub fn is_type(word: &str) -> bool {
    contains(TYPES, word)
}

pub fn is_function(word: &str) -> bool {
    contains(FUNCTIONS, word)
}

/// Keywords that open or join clauses: never coloured as a call, even before `(`.
pub fn is_clause_keyword(word: &str) -> bool {
    contains(CLAUSE_KEYWORDS, word)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_are_sorted() {
        for list in [KEYWORDS, TYPES, FUNCTIONS, CLAUSE_KEYWORDS] {
            assert!(list.windows(2).all(|w| w[0] < w[1]));
        }
    }

    #[test]
    fn case_insensitive() {
        assert!(is_keyword("select"));
        assert!(is_type("VarChar"));
        assert!(is_function("group_concat"));
        assert!(!is_keyword("clients"));
    }
}
