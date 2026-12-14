<?php

namespace App\Http\Controllers\Api\Dashboard;

use App\Http\Controllers\Controller;
use App\Services\UpyunService;
use App\Support\DashboardCacheRegistry;
use Illuminate\Http\JsonResponse;
use Illuminate\Http\Response as HttpResponse;
use Illuminate\Support\Facades\Cache;
use Illuminate\Support\Facades\File;
use Symfony\Component\HttpFoundation\Response;

class MusicController extends Controller
{
    private const COVER_EXTENSIONS = ['jpg', 'jpeg', 'png', 'webp'];

    public function __construct(private readonly ?UpyunService $upyunService = null) {}

    /**
     * 获取所有可用的音乐列表
     */
    public function index(): JsonResponse
    {
        $upyunService = $this->upyunService ?? app(UpyunService::class);

        if (! $upyunService->isConfigured()) {
            return response()->json(['error' => '又拍云未配置'], 503);
        }

        $cacheItem = DashboardCacheRegistry::find(DashboardCacheRegistry::MUSIC_UPYUN_LIST);
        $cacheKey = (string) ($cacheItem['cache_key'] ?? 'musics:upyun:/music:v3');
        $ttlSeconds = (int) ($cacheItem['ttl_seconds'] ?? 21600);

        $musicList = Cache::remember($cacheKey, now()->addSeconds($ttlSeconds), function () use ($upyunService) {
            $result = $upyunService->listDirectory('/music');

            if (! ($result['success'] ?? false)) {
                throw new \RuntimeException($result['message'] ?? '又拍云目录读取失败');
            }

            $files = collect($result['files'] ?? []);
            $lyricBasenames = $files
                ->filter(function (array $file) {
                    return strtolower(pathinfo($file['name'], PATHINFO_EXTENSION)) === 'lrc';
                })
                ->map(fn (array $file): string => (string) pathinfo($file['name'], PATHINFO_FILENAME))
                ->all();

            // 与音频同名的图片作为封面，如「晴天 - 周杰伦.jpg」
            $coverFilenames = $files
                ->filter(function (array $file) {
                    return in_array(
                        strtolower(pathinfo($file['name'], PATHINFO_EXTENSION)),
                        self::COVER_EXTENSIONS,
                        true
                    );
                })
                ->mapWithKeys(fn (array $file): array => [
                    (string) pathinfo($file['name'], PATHINFO_FILENAME) => (string) $file['name'],
                ])
                ->all();

            return $files
                ->filter(function (array $file) {
                    return $this->isSupportedAudioExtension($file['name']);
                })
                ->map(function (array $file) use ($upyunService, $lyricBasenames, $coverFilenames) {
                    $filename = (string) $file['name'];
                    $extension = strtolower(pathinfo($filename, PATHINFO_EXTENSION));
                    $basename = (string) pathinfo($filename, PATHINFO_FILENAME);
                    [$title, $artist] = $this->parseTrackName($basename);
                    $coverFilename = $coverFilenames[$basename] ?? null;

                    return [
                        'name' => $basename,
                        'title' => $title,
                        'artist' => $artist,
                        'cover' => $coverFilename !== null
                            ? $upyunService->buildPublicUrl('/music/' . rawurlencode($coverFilename))
                            : null,
                        'path' => $upyunService->buildPublicUrl('/music/' . rawurlencode($filename)),
                        'size' => (int) $file['length'],
                        'extension' => $extension,
                        'hasLyrics' => in_array($basename, $lyricBasenames, true),
                    ];
                })
                ->values()
                ->toArray();
        });

        return response()->json($musicList);
    }

    /**
     * 读取与音频同名的 LRC 歌词文件
     */
    public function lyrics(string $filename): HttpResponse|JsonResponse
    {
        $upyunService = $this->upyunService ?? app(UpyunService::class);

        if (! $upyunService->isConfigured()) {
            return response()->json(['error' => '又拍云未配置'], 503);
        }

        $basename = pathinfo($filename, PATHINFO_FILENAME);
        $lyricsPath = '/music/' . $basename . '.lrc';
        $result = $upyunService->readFile($lyricsPath);

        if (! ($result['success'] ?? false)) {
            $status = (int) ($result['status'] ?? 500);

            if ($status === 404) {
                return response()->json(['error' => '歌词不存在'], 404);
            }

            return response()->json(
                ['error' => $result['message'] ?? '歌词读取失败'],
                $status > 0 ? $status : 500
            );
        }

        return response($result['body'] ?? '', 200, [
            'Content-Type' => 'text/plain; charset=UTF-8',
            'Cache-Control' => 'public, max-age=300',
        ]);
    }

    /**
     * 下载音乐文件，确保正确的 MIME 类型和响应头
     */
    public function download(string $filename): Response|JsonResponse
    {
        $safeName = basename($filename);

        if ($safeName === '' || $safeName === '.' || $safeName === '..') {
            return response()->json(['error' => '文件不存在'], 404);
        }

        if (! $this->isSupportedAudioExtension($safeName)) {
            return response()->json(['error' => '文件不存在'], 404);
        }

        $musicsDir = realpath(public_path('musics'));
        if ($musicsDir === false) {
            return response()->json(['error' => '文件不存在'], 404);
        }

        $filePath = realpath($musicsDir . DIRECTORY_SEPARATOR . $safeName);

        if ($filePath === false || ! str_starts_with($filePath, $musicsDir . DIRECTORY_SEPARATOR)) {
            return response()->json(['error' => '文件不存在'], 404);
        }

        if (! File::exists($filePath) || ! File::isFile($filePath)) {
            return response()->json(['error' => '文件不存在'], 404);
        }

        $mimeType = $this->getMimeType($filePath);
        $fileSize = File::size($filePath);

        // 设置正确的响应头
        $headers = [
            'Content-Type' => $mimeType,
            'Content-Length' => $fileSize,
            'Accept-Ranges' => 'bytes',
            'Cache-Control' => 'public, max-age=3600',
            'Content-Disposition' => 'inline; filename="' . addslashes($safeName) . '"',
        ];

        // 支持范围请求(用于音频流式播放)
        $rangeHeader = request()->header('Range');
        if ($rangeHeader) {
            if (preg_match('/bytes=(\d*)-(\d*)/', $rangeHeader, $matches)) {
                $start = $matches[1] === '' ? 0 : (int) $matches[1];
                $end = ($matches[2] !== '') ? (int) $matches[2] : ($fileSize - 1);

                // 保证范围合法
                $start = max(0, min($start, $fileSize - 1));
                $end = max($start, min($end, $fileSize - 1));
                $length = $end - $start + 1;

                $headers['Content-Range'] = "bytes $start-$end/$fileSize";
                $headers['Content-Length'] = $length;

                return response()->stream(
                    function () use ($filePath, $start, $length) {
                        $handle = fopen($filePath, 'rb');
                        fseek($handle, $start);
                        $bufferSize = 8192;
                        $remaining = $length;
                        while ($remaining > 0 && ! feof($handle)) {
                            $read = min($bufferSize, $remaining);
                            $buffer = fread($handle, $read);
                            echo $buffer;
                            $remaining -= $read;
                            flush();
                        }
                        fclose($handle);
                    },
                    206,
                    $headers
                );
            }
        }

        // 普通文件下载
        return response()->file($filePath, $headers);
    }

    /**
     * 获取文件的 MIME 类型，确保返回正确的音频类型
     */
    private function getMimeType(string $path): string
    {
        $extension = strtolower(pathinfo($path, PATHINFO_EXTENSION));
        $defaultType = 'application/octet-stream';

        $mimeTypes = [
            'mp3' => 'audio/mpeg',
            'ogg' => 'audio/ogg',
            'wav' => 'audio/wav',
            'flac' => 'audio/flac',
            'm4a' => 'audio/mp4',
            'aac' => 'audio/aac',
        ];

        return $mimeTypes[$extension] ?? $defaultType;
    }

    /**
     * 按「歌名 - 歌手」解析文件名；没有「 - 」时退回第一个「-」，都没有则歌手为空
     *
     * @return array{0: string, 1: string|null}
     */
    private function parseTrackName(string $basename): array
    {
        $separator = str_contains($basename, ' - ') ? ' - ' : '-';
        $parts = explode($separator, $basename, 2);

        if (count($parts) < 2 || trim($parts[0]) === '' || trim($parts[1]) === '') {
            return [trim($basename), null];
        }

        return [trim($parts[0]), trim($parts[1])];
    }

    private function isSupportedAudioExtension(string $filename): bool
    {
        $extension = strtolower(pathinfo($filename, PATHINFO_EXTENSION));

        return in_array($extension, ['mp3', 'ogg', 'wav', 'flac', 'm4a', 'aac'], true);
    }
}
