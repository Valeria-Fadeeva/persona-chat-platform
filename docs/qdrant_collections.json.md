# Эталонный JSON-конфиг создания коллекции (PUT /collections/{name})

Используй этот шаблон для системных коллекций (`melawy_headers`, `melawy_pkgconfig`, `melawy_man`) и для коллекции эпизодов чата (`social_chat_episodes`):

```json
{
  "vectors": {
    "size": 1024,
    "distance": "Cosine",
    "on_disk": true
  },
  "quantization_config": {
    "scalar": {
      "type": "int8",
      "quantile": 0.99,
      "always_ram": true
    }
  },
  "hnsw_config": {
    "m": 16,
    "ef_construct": 128,
    "full_scan_threshold": 10000,
    "on_disk": false
  },
  "optimizers_config": {
    "deleted_threshold": 0.2,
    "vacuum_min_vector_number": 1000,
    "default_segment_number": 4,
    "memmap_threshold": 20000
  },
  "on_disk_payload": true
}
```


# Разбор ключевых параметров (почему выбраны именно эти значения):

* `vectors.on_disk: true` + `on_disk_payload: true`: исходные `float32`-векторы и тексты заголовков/man-страниц хранятся через mmap на твоём 2 ТБ PCIe 4.0 NVMe и не занимают оперативную память в простое.
* `quantization_config.scalar` (`int8`, `quantile: 0.99`, `always_ram: true`): сжимает векторы в 4 раза и держит их в быстрой DDR4, сохраняя 99%+ точности (recall) модели bge-large-en-v1.5.
* `hnsw_config.m: 16, ef_construct: 128`: золотой стандарт для технических текстов и кода — граф строится быстро при индексации через pacman-хук и ищет за 2–4 мс.
* `default_segment_number: 4`: идеально ложится на 4–8 потоков CPU без лишней конкуренции с воркерами `llama.cpp`.

# Обязательные Payload-индексы (критично для скорости и pacman-хуков!)

Если не создать индексы по полям фильтрации, при обновлении пакета через `pacman`-хук или поиске по конкретному пользователю `Qdrant` будет делать полный перебор сегментов. Сразу после создания коллекции выполни `PUT /collections/{name}/index` для ключевых полей:

Коллекция	Поле (field_name)	Тип (field_schema)	Зачем нужно
melawy_headers / pkgconfig / man	file_path	"keyword"	Мгновенное удаление устаревших чанков файла при pacman upgrade (filter: file_path == ...).
melawy_headers / pkgconfig / man	package_name	"keyword"	Поиск строго в рамках конкретного пакета (например, rocm-hip-sdk или systemd).
melawy_headers / pkgconfig / man	doc_type	"keyword"	Разделение поиска между header, pkgconfig и man.
social_chat_episodes	user_id	"keyword"	Железная изоляция памяти собеседников в веб-чате и Telegram (исключает утечку фактов между разными людьми).
social_chat_episodes	channel	"keyword"	Фильтрация по каналу (web / telegram).


# Параметры самого запроса поиска (POST /collections/{name}/points/search)

При поиске из Rust-клиента (melawy-doc-indexer или persona-core) передавай в блок params:

```json
"params": {
  "hnsw_ef": 64,
  "exact": false,
  "quantization": {
    "ignore": false,
    "rescore": true,
    "oversampling": 2.0
  }
}
```


* `rescore: true` + `oversampling: 2.0`: Qdrant сначала мгновенно отбирает в RAM топ-20 кандидатов по сжатым `int8`-векторам, а затем за доли миллисекунды пересчитывает их точный косинусный скор по оригинальным `f32`-векторам с NVMe-диска — в итоге скорость как у `int8`, а точность на 100% совпадает с несжатым `float32`.
