import io
import zlib


class ZstdCompressor:
    def __init__(self, level=3, threads=0):
        pass

    def compress(self, data):
        return zlib.compress(data, 1)


class ZstdDecompressor:
    def stream_reader(self, data):
        return io.BytesIO(zlib.decompress(data))
