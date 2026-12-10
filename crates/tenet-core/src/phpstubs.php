<?php
// Classes et fonctions natives de PHP les plus courantes, pour l'inférence de types et la
// complétion des membres (tenet-core/phptypes.rs). Seules les signatures comptent.

interface Traversable {}
interface Iterator extends Traversable {
    public function current(): mixed;
    public function key(): mixed;
    public function next(): void;
    public function rewind(): void;
    public function valid(): bool;
}
interface IteratorAggregate extends Traversable {
    public function getIterator(): Iterator;
}
interface ArrayAccess {
    public function offsetExists(mixed $offset): bool;
    public function offsetGet(mixed $offset): mixed;
    public function offsetSet(mixed $offset, mixed $value): void;
    public function offsetUnset(mixed $offset): void;
}
interface Countable {
    public function count(): int;
}
interface JsonSerializable {
    public function jsonSerialize(): mixed;
}
interface Stringable {
    public function __toString(): string;
}
interface UnitEnum {
    public static function cases(): array;
}
interface BackedEnum extends UnitEnum {
    public static function from(int|string $value): static;
    public static function tryFrom(int|string $value): ?static;
}

interface Throwable extends Stringable {
    public function getMessage(): string;
    public function getCode(): int;
    public function getFile(): string;
    public function getLine(): int;
    public function getTrace(): array;
    public function getTraceAsString(): string;
    public function getPrevious(): ?Throwable;
}
class Exception implements Throwable {
    protected $message = '';
    protected $code = 0;
    protected string $file = '';
    protected int $line = 0;
    public function __construct(string $message = "", int $code = 0, ?Throwable $previous = null) {}
    final public function getMessage(): string {}
    final public function getCode(): int {}
    final public function getFile(): string {}
    final public function getLine(): int {}
    final public function getTrace(): array {}
    final public function getTraceAsString(): string {}
    final public function getPrevious(): ?Throwable {}
    public function __toString(): string {}
}
class Error implements Throwable {
    public function __construct(string $message = "", int $code = 0, ?Throwable $previous = null) {}
    final public function getMessage(): string {}
    final public function getCode(): int {}
    final public function getFile(): string {}
    final public function getLine(): int {}
    final public function getTrace(): array {}
    final public function getTraceAsString(): string {}
    final public function getPrevious(): ?Throwable {}
    public function __toString(): string {}
}
class ErrorException extends Exception {
    public function __construct(string $message = "", int $code = 0, int $severity = E_ERROR, ?string $filename = null, ?int $line = null, ?Throwable $previous = null) {}
    final public function getSeverity(): int {}
}
class TypeError extends Error {}
class ValueError extends Error {}
class ArgumentCountError extends TypeError {}
class ArithmeticError extends Error {}
class DivisionByZeroError extends ArithmeticError {}
class JsonException extends Exception {}
class LogicException extends Exception {}
class BadFunctionCallException extends LogicException {}
class BadMethodCallException extends BadFunctionCallException {}
class DomainException extends LogicException {}
class InvalidArgumentException extends LogicException {}
class LengthException extends LogicException {}
class OutOfRangeException extends LogicException {}
class RuntimeException extends Exception {}
class OutOfBoundsException extends RuntimeException {}
class OverflowException extends RuntimeException {}
class RangeException extends RuntimeException {}
class UnderflowException extends RuntimeException {}
class UnexpectedValueException extends RuntimeException {}

final class Closure {
    public static function fromCallable(callable $callback): Closure {}
    public function bindTo(?object $newThis, object|string|null $newScope = "static"): ?Closure {}
    public static function bind(Closure $closure, ?object $newThis, object|string|null $newScope = "static"): ?Closure {}
    public function call(object $newThis, mixed ...$args): mixed {}
}
final class Generator implements Iterator {
    public function current(): mixed {}
    public function key(): mixed {}
    public function next(): void {}
    public function rewind(): void {}
    public function valid(): bool {}
    public function send(mixed $value): mixed {}
    public function getReturn(): mixed {}
    public function throw(Throwable $exception): mixed {}
}
class stdClass {}

interface DateTimeInterface {
    const ATOM = "Y-m-d\\TH:i:sP";
    const ISO8601 = "Y-m-d\\TH:i:sO";
    const RFC2822 = "D, d M Y H:i:s O";
    const RFC3339 = "Y-m-d\\TH:i:sP";
    const W3C = "Y-m-d\\TH:i:sP";
    public function format(string $format): string;
    public function getTimezone(): DateTimeZone|false;
    public function getOffset(): int;
    public function getTimestamp(): int;
    public function diff(DateTimeInterface $targetObject, bool $absolute = false): DateInterval;
}
class DateTime implements DateTimeInterface {
    public function __construct(string $datetime = "now", ?DateTimeZone $timezone = null) {}
    public function format(string $format): string {}
    public function modify(string $modifier): static|false {}
    public function add(DateInterval $interval): static {}
    public function sub(DateInterval $interval): static {}
    public function setDate(int $year, int $month, int $day): static {}
    public function setISODate(int $year, int $week, int $dayOfWeek = 1): static {}
    public function setTime(int $hour, int $minute, int $second = 0, int $microsecond = 0): static {}
    public function setTimestamp(int $timestamp): static {}
    public function setTimezone(DateTimeZone $timezone): static {}
    public function getTimezone(): DateTimeZone|false {}
    public function getOffset(): int {}
    public function getTimestamp(): int {}
    public function diff(DateTimeInterface $targetObject, bool $absolute = false): DateInterval {}
    public static function createFromFormat(string $format, string $datetime, ?DateTimeZone $timezone = null): static|false {}
    public static function createFromImmutable(DateTimeImmutable $object): static {}
    public static function createFromInterface(DateTimeInterface $object): static {}
    public static function getLastErrors(): array|false {}
}
class DateTimeImmutable implements DateTimeInterface {
    public function __construct(string $datetime = "now", ?DateTimeZone $timezone = null) {}
    public function format(string $format): string {}
    public function modify(string $modifier): static|false {}
    public function add(DateInterval $interval): static {}
    public function sub(DateInterval $interval): static {}
    public function setDate(int $year, int $month, int $day): static {}
    public function setTime(int $hour, int $minute, int $second = 0, int $microsecond = 0): static {}
    public function setTimestamp(int $timestamp): static {}
    public function setTimezone(DateTimeZone $timezone): static {}
    public function getTimezone(): DateTimeZone|false {}
    public function getOffset(): int {}
    public function getTimestamp(): int {}
    public function diff(DateTimeInterface $targetObject, bool $absolute = false): DateInterval {}
    public static function createFromFormat(string $format, string $datetime, ?DateTimeZone $timezone = null): static|false {}
    public static function createFromMutable(DateTime $object): static {}
    public static function createFromInterface(DateTimeInterface $object): static {}
}
class DateTimeZone {
    const UTC = 1024;
    const EUROPE = 128;
    public function __construct(string $timezone) {}
    public function getName(): string {}
    public function getOffset(DateTimeInterface $datetime): int {}
    public function getLocation(): array|false {}
    public static function listIdentifiers(int $timezoneGroup = 2047, ?string $countryCode = null): array {}
}
class DateInterval {
    public int $y;
    public int $m;
    public int $d;
    public int $h;
    public int $i;
    public int $s;
    public float $f;
    public int $invert;
    public mixed $days;
    public function __construct(string $duration) {}
    public function format(string $format): string {}
    public static function createFromDateString(string $datetime): DateInterval|false {}
}
class DatePeriod implements IteratorAggregate {
    const EXCLUDE_START_DATE = 1;
    public function __construct(DateTimeInterface $start, DateInterval $interval, int|DateTimeInterface $end, int $options = 0) {}
    public function getStartDate(): DateTimeInterface {}
    public function getEndDate(): ?DateTimeInterface {}
    public function getDateInterval(): DateInterval {}
    public function getIterator(): Iterator {}
}

class PDO {
    const ATTR_ERRMODE = 3;
    const ERRMODE_EXCEPTION = 2;
    const ATTR_DEFAULT_FETCH_MODE = 19;
    const FETCH_ASSOC = 2;
    const FETCH_NUM = 3;
    const FETCH_OBJ = 5;
    const FETCH_COLUMN = 7;
    const PARAM_INT = 1;
    const PARAM_STR = 2;
    const PARAM_NULL = 0;
    const PARAM_BOOL = 5;
    public function __construct(string $dsn, ?string $username = null, ?string $password = null, ?array $options = null) {}
    public function prepare(string $query, array $options = []): PDOStatement|false {}
    public function query(string $query, ?int $fetchMode = null, mixed ...$fetchModeArgs): PDOStatement|false {}
    public function exec(string $statement): int|false {}
    public function quote(string $string, int $type = PDO::PARAM_STR): string|false {}
    public function lastInsertId(?string $name = null): string|false {}
    public function beginTransaction(): bool {}
    public function commit(): bool {}
    public function rollBack(): bool {}
    public function inTransaction(): bool {}
    public function setAttribute(int $attribute, mixed $value): bool {}
    public function getAttribute(int $attribute): mixed {}
    public function errorCode(): ?string {}
    public function errorInfo(): array {}
}
class PDOStatement implements IteratorAggregate {
    public string $queryString;
    public function execute(?array $params = null): bool {}
    public function fetch(int $mode = PDO::FETCH_DEFAULT, int $cursorOrientation = PDO::FETCH_ORI_NEXT, int $cursorOffset = 0): mixed {}
    public function fetchAll(int $mode = PDO::FETCH_DEFAULT, mixed ...$args): array {}
    public function fetchColumn(int $column = 0): mixed {}
    public function fetchObject(?string $class = "stdClass", array $constructorArgs = []): object|false {}
    public function bindValue(int|string $param, mixed $value, int $type = PDO::PARAM_STR): bool {}
    public function bindParam(int|string $param, mixed &$var, int $type = PDO::PARAM_STR, int $maxLength = 0, mixed $driverOptions = null): bool {}
    public function rowCount(): int {}
    public function columnCount(): int {}
    public function closeCursor(): bool {}
    public function setFetchMode(int $mode, mixed ...$args): bool {}
    public function errorCode(): ?string {}
    public function errorInfo(): array {}
    public function getIterator(): Iterator {}
}
class PDOException extends RuntimeException {
    public ?array $errorInfo = null;
}

class mysqli {
    public int|string $affected_rows;
    public int|string $insert_id;
    public int $errno;
    public string $error;
    public int $num_rows;
    public function __construct(?string $hostname = null, ?string $username = null, ?string $password = null, ?string $database = null, ?int $port = null, ?string $socket = null) {}
    public function query(string $query, int $result_mode = MYSQLI_STORE_RESULT): mysqli_result|bool {}
    public function prepare(string $query): mysqli_stmt|false {}
    public function real_escape_string(string $string): string {}
    public function escape_string(string $string): string {}
    public function select_db(string $database): bool {}
    public function set_charset(string $charset): bool {}
    public function multi_query(string $query): bool {}
    public function begin_transaction(int $flags = 0, ?string $name = null): bool {}
    public function commit(int $flags = 0, ?string $name = null): bool {}
    public function rollback(int $flags = 0, ?string $name = null): bool {}
    public function close(): bool {}
    public function ping(): bool {}
}
class mysqli_result implements IteratorAggregate {
    public int $num_rows;
    public int $field_count;
    public function fetch_assoc(): array|null|false {}
    public function fetch_array(int $mode = MYSQLI_BOTH): array|null|false {}
    public function fetch_row(): array|null|false {}
    public function fetch_object(string $class = "stdClass", array $constructor_args = []): object|null|false {}
    public function fetch_all(int $mode = MYSQLI_NUM): array {}
    public function fetch_column(int $column = 0): null|int|float|string|false {}
    public function free(): void {}
    public function data_seek(int $offset): bool {}
    public function getIterator(): Iterator {}
}
class mysqli_stmt {
    public int|string $affected_rows;
    public int|string $insert_id;
    public int|string $num_rows;
    public string $error;
    public function bind_param(string $types, mixed &...$vars): bool {}
    public function execute(?array $params = null): bool {}
    public function get_result(): mysqli_result|false {}
    public function fetch(): ?bool {}
    public function close(): bool {}
}

class ZipArchive implements Countable {
    const CREATE = 1;
    const OVERWRITE = 8;
    const EXCL = 2;
    const RDONLY = 16;
    public int $numFiles;
    public string $filename;
    public function open(string $filename, int $flags = 0): bool|int {}
    public function close(): bool {}
    public function addFile(string $filepath, string $entryname = "", int $start = 0, int $length = 0, int $flags = 0): bool {}
    public function addFromString(string $name, string $content, int $flags = 0): bool {}
    public function addEmptyDir(string $dirname, int $flags = 0): bool {}
    public function extractTo(string $pathto, array|string|null $files = null): bool {}
    public function getFromName(string $name, int $len = 0, int $flags = 0): string|false {}
    public function getFromIndex(int $index, int $len = 0, int $flags = 0): string|false {}
    public function getNameIndex(int $index, int $flags = 0): string|false {}
    public function statIndex(int $index, int $flags = 0): array|false {}
    public function statName(string $name, int $flags = 0): array|false {}
    public function deleteName(string $name): bool {}
    public function locateName(string $name, int $flags = 0): int|false {}
    public function setPassword(string $password): bool {}
    public function count(): int {}
}

class SplFileInfo implements Stringable {
    public function __construct(string $filename) {}
    public function getPath(): string {}
    public function getFilename(): string {}
    public function getExtension(): string {}
    public function getBasename(string $suffix = ""): string {}
    public function getPathname(): string {}
    public function getRealPath(): string|false {}
    public function getSize(): int|false {}
    public function getMTime(): int|false {}
    public function getType(): string|false {}
    public function isDir(): bool {}
    public function isFile(): bool {}
    public function isReadable(): bool {}
    public function isWritable(): bool {}
    public function openFile(string $mode = "r", bool $useIncludePath = false, $context = null): SplFileObject {}
    public function __toString(): string {}
}
class SplFileObject extends SplFileInfo implements RecursiveIterator {
    const DROP_NEW_LINE = 1;
    const READ_AHEAD = 2;
    const SKIP_EMPTY = 4;
    const READ_CSV = 8;
    public function __construct(string $filename, string $mode = "r", bool $useIncludePath = false, $context = null) {}
    public function eof(): bool {}
    public function fgets(): string {}
    public function fgetcsv(string $separator = ",", string $enclosure = "\"", string $escape = "\\"): array|false {}
    public function fputcsv(array $fields, string $separator = ",", string $enclosure = "\"", string $escape = "\\", string $eol = "\n"): int|false {}
    public function fwrite(string $data, int $length = 0): int|false {}
    public function fread(int $length): string|false {}
    public function setFlags(int $flags): void {}
    public function setCsvControl(string $separator = ",", string $enclosure = "\"", string $escape = "\\"): void {}
    public function seek(int $line): void {}
    public function current(): string|array|false {}
    public function key(): int {}
    public function next(): void {}
    public function rewind(): void {}
    public function valid(): bool {}
}
class SplTempFileObject extends SplFileObject {
    public function __construct(int $maxMemory = 2097152) {}
}
interface RecursiveIterator extends Iterator {
    public function hasChildren(): bool;
    public function getChildren(): ?RecursiveIterator;
}
interface OuterIterator extends Iterator {
    public function getInnerIterator(): ?Iterator;
}
class DirectoryIterator extends SplFileInfo implements Iterator {
    public function __construct(string $directory) {}
    public function isDot(): bool {}
    public function current(): mixed {}
    public function key(): mixed {}
    public function next(): void {}
    public function rewind(): void {}
    public function valid(): bool {}
}
class FilesystemIterator extends DirectoryIterator {
    const SKIP_DOTS = 4096;
    public function __construct(string $directory, int $flags = 4096) {}
}
class RecursiveDirectoryIterator extends FilesystemIterator implements RecursiveIterator {
    public function __construct(string $directory, int $flags = 0) {}
    public function hasChildren(bool $allowLinks = false): bool {}
    public function getChildren(): RecursiveDirectoryIterator {}
    public function getSubPath(): string {}
    public function getSubPathname(): string {}
}
class RecursiveIteratorIterator implements OuterIterator {
    const LEAVES_ONLY = 0;
    const SELF_FIRST = 1;
    const CHILD_FIRST = 2;
    public function __construct(Traversable $iterator, int $mode = RecursiveIteratorIterator::LEAVES_ONLY, int $flags = 0) {}
    public function getDepth(): int {}
    public function getSubIterator(?int $level = null): ?RecursiveIterator {}
    public function getInnerIterator(): RecursiveIterator {}
    public function setMaxDepth(int $maxDepth = -1): void {}
    public function current(): mixed {}
    public function key(): mixed {}
    public function next(): void {}
    public function rewind(): void {}
    public function valid(): bool {}
}
class ArrayIterator implements Iterator, ArrayAccess, Countable {
    public function __construct(array|object $array = [], int $flags = 0) {}
    public function getArrayCopy(): array {}
    public function count(): int {}
    public function current(): mixed {}
    public function key(): mixed {}
    public function next(): void {}
    public function rewind(): void {}
    public function valid(): bool {}
    public function offsetExists(mixed $key): bool {}
    public function offsetGet(mixed $key): mixed {}
    public function offsetSet(mixed $key, mixed $value): void {}
    public function offsetUnset(mixed $key): void {}
}
class ArrayObject implements IteratorAggregate, ArrayAccess, Countable {
    public function __construct(array|object $array = [], int $flags = 0, string $iteratorClass = ArrayIterator::class) {}
    public function append(mixed $value): void {}
    public function getArrayCopy(): array {}
    public function count(): int {}
    public function getIterator(): Iterator {}
    public function offsetExists(mixed $key): bool {}
    public function offsetGet(mixed $key): mixed {}
    public function offsetSet(mixed $key, mixed $value): void {}
    public function offsetUnset(mixed $key): void {}
}
class SplObjectStorage implements Countable, Iterator, ArrayAccess {
    public function attach(object $object, mixed $info = null): void {}
    public function detach(object $object): void {}
    public function contains(object $object): bool {}
    public function count(int $mode = COUNT_NORMAL): int {}
    public function current(): object {}
    public function key(): int {}
    public function next(): void {}
    public function rewind(): void {}
    public function valid(): bool {}
    public function offsetExists($object): bool {}
    public function offsetGet($object): mixed {}
    public function offsetSet($object, mixed $info = null): void {}
    public function offsetUnset($object): void {}
}
class SplDoublyLinkedList implements Iterator, Countable, ArrayAccess {
    public function push(mixed $value): void {}
    public function pop(): mixed {}
    public function shift(): mixed {}
    public function unshift(mixed $value): void {}
    public function top(): mixed {}
    public function bottom(): mixed {}
    public function isEmpty(): bool {}
    public function count(): int {}
    public function toArray(): array {}
    public function current(): mixed {}
    public function key(): int {}
    public function next(): void {}
    public function rewind(): void {}
    public function valid(): bool {}
    public function offsetExists($index): bool {}
    public function offsetGet($index): mixed {}
    public function offsetSet($index, mixed $value): void {}
    public function offsetUnset($index): void {}
}
class SplQueue extends SplDoublyLinkedList {
    public function enqueue(mixed $value): void {}
    public function dequeue(): mixed {}
}
class SplStack extends SplDoublyLinkedList {}

class SimpleXMLElement implements Stringable, Countable, RecursiveIterator {
    public function __construct(string $data, int $options = 0, bool $dataIsURL = false, string $namespaceOrPrefix = "", bool $isPrefix = false) {}
    public function xpath(string $expression): array|null|false {}
    public function asXML(?string $filename = null): string|bool {}
    public function attributes(?string $namespaceOrPrefix = null, bool $isPrefix = false): ?SimpleXMLElement {}
    public function children(?string $namespaceOrPrefix = null, bool $isPrefix = false): ?SimpleXMLElement {}
    public function addChild(string $qualifiedName, ?string $value = null, ?string $namespace = null): ?SimpleXMLElement {}
    public function addAttribute(string $qualifiedName, string $value, ?string $namespace = null): void {}
    public function getName(): string {}
    public function getNamespaces(bool $recursive = false): array {}
    public function registerXPathNamespace(string $prefix, string $namespace): bool {}
    public function count(): int {}
    public function __toString(): string {}
    public function current(): SimpleXMLElement {}
    public function key(): string {}
    public function next(): void {}
    public function rewind(): void {}
    public function valid(): bool {}
    public function hasChildren(): bool {}
    public function getChildren(): ?SimpleXMLElement {}
}
class DOMNode {
    public string $nodeName;
    public ?string $nodeValue;
    public int $nodeType;
    public ?DOMNode $parentNode;
    public DOMNodeList $childNodes;
    public ?DOMNode $firstChild;
    public ?DOMNode $lastChild;
    public ?DOMNode $previousSibling;
    public ?DOMNode $nextSibling;
    public ?DOMNamedNodeMap $attributes;
    public ?DOMDocument $ownerDocument;
    public string $textContent;
    public function appendChild(DOMNode $node): DOMNode|false {}
    public function insertBefore(DOMNode $node, ?DOMNode $child = null): DOMNode|false {}
    public function removeChild(DOMNode $child): DOMNode|false {}
    public function replaceChild(DOMNode $node, DOMNode $child): DOMNode|false {}
    public function cloneNode(bool $deep = false): DOMNode|false {}
    public function hasChildNodes(): bool {}
    public function hasAttributes(): bool {}
    public function getNodePath(): ?string {}
}
class DOMNamedNodeMap implements IteratorAggregate, Countable {
    public int $length;
    public function getNamedItem(string $qualifiedName): ?DOMNode {}
    public function item(int $index): ?DOMNode {}
    public function count(): int {}
    public function getIterator(): Iterator {}
}
class DOMNodeList implements IteratorAggregate, Countable {
    public int $length;
    public function item(int $index): DOMElement|DOMNode|null {}
    public function count(): int {}
    public function getIterator(): Iterator {}
}
class DOMElement extends DOMNode {
    public string $tagName;
    public function getAttribute(string $qualifiedName): string {}
    public function setAttribute(string $qualifiedName, string $value): DOMAttr|bool {}
    public function removeAttribute(string $qualifiedName): bool {}
    public function hasAttribute(string $qualifiedName): bool {}
    public function getElementsByTagName(string $qualifiedName): DOMNodeList {}
}
class DOMAttr extends DOMNode {
    public string $name;
    public string $value;
}
class DOMDocument extends DOMNode {
    public ?DOMElement $documentElement;
    public bool $formatOutput;
    public bool $preserveWhiteSpace;
    public ?string $encoding;
    public function __construct(string $version = "1.0", string $encoding = "") {}
    public function loadXML(string $source, int $options = 0): bool {}
    public function loadHTML(string $source, int $options = 0): bool {}
    public function load(string $filename, int $options = 0): bool {}
    public function saveXML(?DOMNode $node = null, int $options = 0): string|false {}
    public function saveHTML(?DOMNode $node = null): string|false {}
    public function save(string $filename, int $options = 0): int|false {}
    public function createElement(string $localName, string $value = ""): DOMElement|false {}
    public function createElementNS(?string $namespace, string $qualifiedName, string $value = ""): DOMElement|false {}
    public function createTextNode(string $data): DOMText {}
    public function createAttribute(string $localName): DOMAttr|false {}
    public function getElementById(string $elementId): ?DOMElement {}
    public function getElementsByTagName(string $qualifiedName): DOMNodeList {}
    public function importNode(DOMNode $node, bool $deep = false): DOMNode|false {}
}
class DOMText extends DOMNode {
    public string $wholeText;
}
class DOMXPath {
    public function __construct(DOMDocument $document, bool $registerNodeNS = true) {}
    public function query(string $expression, ?DOMNode $contextNode = null, bool $registerNodeNS = true): DOMNodeList|false {}
    public function evaluate(string $expression, ?DOMNode $contextNode = null, bool $registerNodeNS = true): mixed {}
    public function registerNamespace(string $prefix, string $namespace): bool {}
}

class ReflectionClass {
    public string $name;
    public function __construct(object|string $objectOrClass) {}
    public function getName(): string {}
    public function getShortName(): string {}
    public function getMethods(?int $filter = null): array {}
    public function getMethod(string $name): ReflectionMethod {}
    public function getProperties(?int $filter = null): array {}
    public function getProperty(string $name): ReflectionProperty {}
    public function hasMethod(string $name): bool {}
    public function hasProperty(string $name): bool {}
    public function getConstants(?int $filter = null): array {}
    public function getParentClass(): ReflectionClass|false {}
    public function implementsInterface(ReflectionClass|string $interface): bool {}
    public function isSubclassOf(ReflectionClass|string $class): bool {}
    public function newInstance(mixed ...$args): object {}
    public function newInstanceArgs(array $args = []): ?object {}
    public function getAttributes(?string $name = null, int $flags = 0): array {}
    public function getDocComment(): string|false {}
    public function getFileName(): string|false {}
}
class ReflectionMethod {
    public string $name;
    public string $class;
    public function __construct(object|string $objectOrMethod, ?string $method = null) {}
    public function getName(): string {}
    public function getParameters(): array {}
    public function getDocComment(): string|false {}
    public function invoke(?object $object, mixed ...$args): mixed {}
    public function invokeArgs(?object $object, array $args = []): mixed {}
    public function isPublic(): bool {}
    public function isStatic(): bool {}
    public function setAccessible(bool $accessible): void {}
}
class ReflectionProperty {
    public string $name;
    public string $class;
    public function getName(): string {}
    public function getValue(?object $object = null): mixed {}
    public function setValue(mixed $objectOrValue, mixed $value = null): void {}
    public function setAccessible(bool $accessible): void {}
    public function getDocComment(): string|false {}
}

class CURLFile {
    public string $name;
    public string $mime;
    public string $postname;
    public function __construct(string $filename, ?string $mime_type = null, ?string $posted_filename = null) {}
    public function getFilename(): string {}
    public function getMimeType(): string {}
    public function getPostFilename(): string {}
}
class finfo {
    public function __construct(int $flags = FILEINFO_NONE, ?string $magic_database = null) {}
    public function file(string $filename, int $flags = FILEINFO_NONE, $context = null): string|false {}
    public function buffer(string $string, int $flags = FILEINFO_NONE, $context = null): string|false {}
}
class NumberFormatter {
    const DECIMAL = 1;
    const CURRENCY = 2;
    const PERCENT = 3;
    public function __construct(string $locale, int $style, ?string $pattern = null) {}
    public function format(int|float $num, int $type = NumberFormatter::TYPE_DEFAULT): string|false {}
    public function formatCurrency(float $amount, string $currency): string|false {}
    public function parse(string $string, int $type = NumberFormatter::TYPE_DOUBLE, &$offset = null): int|float|false {}
    public function setAttribute(int $attribute, int|float $value): bool {}
}
class IntlDateFormatter {
    const FULL = 0;
    const LONG = 1;
    const MEDIUM = 2;
    const SHORT = 3;
    const NONE = -1;
    public function __construct(?string $locale, int $dateType = IntlDateFormatter::FULL, int $timeType = IntlDateFormatter::FULL, $timezone = null, $calendar = null, ?string $pattern = null) {}
    public function format($datetime): string|false {}
    public function setPattern(string $pattern): bool {}
    public function getPattern(): string|false {}
}
class Redis {
    public function connect(string $host, int $port = 6379, float $timeout = 0, ?string $persistent_id = null, int $retry_interval = 0, float $read_timeout = 0, ?array $context = null): bool {}
    public function pconnect(string $host, int $port = 6379, float $timeout = 0, ?string $persistent_id = null, int $retry_interval = 0, float $read_timeout = 0, ?array $context = null): bool {}
    public function auth(mixed $credentials): Redis|bool {}
    public function select(int $db): Redis|bool {}
    public function get(string $key): mixed {}
    public function set(string $key, mixed $value, mixed $options = null): Redis|string|bool {}
    public function setex(string $key, int $expire, mixed $value): Redis|bool {}
    public function setnx(string $key, mixed $value): Redis|bool {}
    public function del(array|string $key, string ...$other_keys): Redis|int|false {}
    public function exists(mixed $key, mixed ...$other_keys): Redis|int|bool {}
    public function expire(string $key, int $timeout, ?string $mode = null): Redis|bool {}
    public function ttl(string $key): Redis|int|false {}
    public function incr(string $key, int $by = 1): Redis|int|false {}
    public function incrBy(string $key, int $value): Redis|int|false {}
    public function decr(string $key, int $by = 1): Redis|int|false {}
    public function keys(string $pattern): Redis|array|false {}
    public function hGet(string $key, string $member): mixed {}
    public function hSet(string $key, mixed ...$fields_and_vals): Redis|int|false {}
    public function hGetAll(string $key): Redis|array|false {}
    public function hDel(string $key, string $field, string ...$other_fields): Redis|int|false {}
    public function hIncrBy(string $key, string $field, int $value): Redis|int|false {}
    public function lPush(string $key, mixed ...$elements): Redis|int|false {}
    public function rPush(string $key, mixed ...$elements): Redis|int|false {}
    public function lPop(string $key, int $count = 0): Redis|bool|string|array {}
    public function rPop(string $key, int $count = 0): Redis|array|string|bool {}
    public function lRange(string $key, int $start, int $end): Redis|array|false {}
    public function sAdd(string $key, mixed $value, mixed ...$other_values): Redis|int|false {}
    public function sMembers(string $key): Redis|array|false {}
    public function zAdd(string $key, array|float $score_or_options, mixed ...$more_scores_and_mems): Redis|int|float|false {}
    public function zRange(string $key, string|int $start, string|int $end, array|bool|null $options = null): Redis|array|false {}
    public function multi(int $value = Redis::MULTI): bool|Redis {}
    public function exec(): Redis|array|false {}
    public function pipeline(): bool|Redis {}
    public function publish(string $channel, string $message): Redis|int|false {}
    public function close(): bool {}
    public function ping(?string $message = null): Redis|string|bool {}
    public function flushDB(?bool $sync = null): Redis|bool {}
}

final class WeakMap implements ArrayAccess, Countable, IteratorAggregate {
    public function count(): int {}
    public function getIterator(): Iterator {}
    public function offsetExists($object): bool {}
    public function offsetGet($object): mixed {}
    public function offsetSet($object, mixed $value): void {}
    public function offsetUnset($object): void {}
}

function date_create(string $datetime = "now", ?DateTimeZone $timezone = null): DateTime|false {}
function date_create_immutable(string $datetime = "now", ?DateTimeZone $timezone = null): DateTimeImmutable|false {}
function date_create_from_format(string $format, string $datetime, ?DateTimeZone $timezone = null): DateTime|false {}
function date_diff(DateTimeInterface $baseObject, DateTimeInterface $targetObject, bool $absolute = false): DateInterval {}
function simplexml_load_string(string $data, ?string $class_name = SimpleXMLElement::class, int $options = 0, string $namespace_or_prefix = "", bool $is_prefix = false): SimpleXMLElement|false {}
function simplexml_load_file(string $filename, ?string $class_name = SimpleXMLElement::class, int $options = 0, string $namespace_or_prefix = "", bool $is_prefix = false): SimpleXMLElement|false {}
function mysqli_connect(?string $hostname = null, ?string $username = null, ?string $password = null, ?string $database = null, ?int $port = null, ?string $socket = null): mysqli|false {}
function mysqli_query(mysqli $mysql, string $query, int $result_mode = MYSQLI_STORE_RESULT): mysqli_result|bool {}
function mysqli_prepare(mysqli $mysql, string $query): mysqli_stmt|false {}
function dom_import_simplexml(object $node): DOMElement {}
function timezone_open(string $timezone): DateTimeZone|false {}
